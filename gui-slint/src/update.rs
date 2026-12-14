//! 自动更新：检查、下载、流式 SHA256 校验、安全解压与原地替换。
//!
//! 本模块不负责停止连接程序、退出或重启；调用方应在 [`install`] 前停止
//! liyou-agent，并在安装成功后自行重启。所有面向 UI 的顶层错误均为中文白话，
//! URL、路径和底层错误只进入追加式诊断日志或 anyhow 的内部错误链。

use crate::config::data_dir;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// 当前 GUI 版本，始终来自 Cargo.toml，避免多处维护漂移。
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(45);
const DOWNLOAD_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 10_000;
const COPY_BUFFER_SIZE: usize = 256 * 1024;
const PACKAGE_NAME: &str = "LiLink-update.zip";
const PART_NAME: &str = "LiLink-update.zip.part";
const STAGE_NAME: &str = "stage";

const MSG_CHECK_FAILED: &str = "暂时无法检查更新，请稍后重试";
const MSG_INCOMPLETE: &str = "更新信息不完整，请稍后重试";
const MSG_NOT_NEWER: &str = "当前已是最新版本";
const MSG_DOWNLOAD: &str = "下载未完成，请检查网络和磁盘空间后重试";
const MSG_SAVE: &str = "无法保存更新包，请检查磁盘空间和目录权限后重试";
const MSG_HASH: &str = "安装包校验未通过，已删除下载文件，请稍后重试";
const MSG_EXTRACT: &str = "安装包解压失败，已保留当前版本";
const MSG_CONTENT: &str = "安装包内容不完整，已放弃本次升级";
const MSG_PREPARE: &str = "升级准备失败，请检查磁盘空间和目录权限后重试";
const MSG_ROLLBACK_OK: &str = "升级未完成，已恢复为原版本";
const MSG_ROLLBACK_FAILED: &str = "升级未完成，当前程序可能需要修复，请重新安装后重试";

/// 更新说明按条展示：优先换行，其次兼容分号分隔的旧文案；
/// 去掉后台可能已填写的序号、圆点或短横线，避免界面重复编号。
pub fn note_lines(notes: &str) -> Vec<String> {
    let mut items = Vec::new();
    for raw_line in notes.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // 后台单行文案常用中文分号列出多条；正文里的逗号和句号不拆。
        let parts: Vec<&str> = if !line.contains('\n') && line.contains('；') {
            line.split('；').collect()
        } else {
            vec![line]
        };
        for part in parts {
            let mut text = part.trim();
            if text.is_empty() {
                continue;
            }
            // 仅剥离开头的列表标记，如“1.”“1、”“(1)”“·”“-”。
            text = text.trim_start_matches(['·', '•', '●', '-', '*', ' ']);
            if let Some(rest) = text.strip_prefix('(') {
                if let Some(end) = rest.find(')') {
                    if !rest[..end].is_empty()
                        && rest[..end].chars().all(|c| c.is_ascii_digit())
                    {
                        text = rest[end + 1..].trim_start();
                    }
                }
            } else if let Some(rest) = text.strip_prefix('（') {
                if let Some(end) = rest.find('）') {
                    if !rest[..end].is_empty()
                        && rest[..end].chars().all(|c| c.is_ascii_digit())
                    {
                        text = rest[end + '）'.len_utf8()..].trim_start();
                    }
                }
            }
            let digit_end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
            if digit_end > 0 && digit_end <= 3 {
                let rest = text[digit_end..].trim_start();
                for mark in ['.', '、', '．', ')'] {
                    if let Some(after) = rest.strip_prefix(mark) {
                        text = after.trim_start();
                        break;
                    }
                }
            }
            if !text.is_empty() {
                items.push(text.to_string());
            }
        }
    }
    if items.is_empty() {
        vec!["修复已知问题，提升使用稳定性。".to_string()]
    } else {
        items
    }
}

/// 返回给界面的更新信息。URL 与摘要不进入该结构，避免意外显示到 UI。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub has_update: bool,
    pub version: String,
    pub notes: String,
    pub current_version: String,
}

/// 已下载、校验并解压完成的更新。路径字段由平台内部保存。
#[derive(Debug, Clone)]
pub struct PreparedUpdate {
    /// 本次准备安装的目标版本。
    pub target_version: String,
    #[cfg(windows)]
    windows: WindowsUpdatePaths,
    #[cfg(target_os = "macos")]
    macos: MacUpdatePaths,
}

#[cfg(windows)]
#[derive(Debug, Clone)]
struct WindowsUpdatePaths {
    current_exe: PathBuf,
    agent_exe: PathBuf,
    new_gui: PathBuf,
    new_agent: PathBuf,
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
struct MacUpdatePaths {
    current_bundle: PathBuf,
    new_bundle: PathBuf,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LatestInfo {
    #[serde(default)]
    version: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    notes: String,
    // releasedAt 不参与安装；服务端返回的未知字段会被 serde 忽略。
}

#[derive(Debug, Deserialize)]
struct LatestEnvelope {
    code: i32,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    data: Option<LatestInfo>,
}

/// 追加一条更新诊断日志到 data_dir()/update/update.log。
/// 该函数永不向调用方抛出错误，也不会输出到 UI。
pub fn update_log(message: impl AsRef<str>) {
    let dir = data_dir().join("update");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("update.log");
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let clean = message
        .as_ref()
        .replace(['\r', '\n'], " ")
        .chars()
        .take(8192)
        .collect::<String>();
    let _ = writeln!(
        file,
        "{} {clean}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f")
    );
}

/// 构造顶层为友好文案、内部保留诊断链的 anyhow 错误。
fn user_error(public: &str, detail: impl std::fmt::Display) -> anyhow::Error {
    update_log(format!("{public} | detail: {detail}"));
    anyhow!(detail.to_string()).context(public.to_string())
}

/// 语义化版本比较：new_ver > current 时返回 true。
/// 兼容旧版的 v 前缀、缺段补零和 `1.2.3-beta` 这类后缀；非法数字按 0 处理。
pub fn semver_greater(current: &str, new_ver: &str) -> bool {
    let current = semver_parts(current);
    let new_ver = semver_parts(new_ver);
    for i in 0..3 {
        if new_ver[i] != current[i] {
            return new_ver[i] > current[i];
        }
    }
    false
}

/// 旧版命名兼容入口。
#[allow(non_snake_case, dead_code)]
pub fn semverGreater(current: &str, new_ver: &str) -> bool {
    semver_greater(current, new_ver)
}

fn semver_parts(input: &str) -> [u64; 3] {
    let mut out = [0_u64; 3];
    let mut text = input.trim();
    if let Some(rest) = text.strip_prefix('v').or_else(|| text.strip_prefix('V')) {
        text = rest.trim_start();
    }

    // 与旧版 SplitN(..., 3) 一致：第三段之后的后缀留在第三段中，读取开头数字。
    for (index, part) in text.splitn(3, '.').enumerate() {
        if index >= 3 {
            break;
        }
        let mut value = 0_u64;
        for ch in part.chars() {
            let Some(digit) = ch.to_digit(10) else {
                break;
            };
            value = value.saturating_mul(10).saturating_add(u64::from(digit));
        }
        out[index] = value;
    }
    out
}

fn normalize_base(base: &str) -> String {
    base.trim().trim_end_matches('/').to_string()
}

fn update_dir() -> PathBuf {
    data_dir().join("update")
}

#[cfg(target_os = "macos")]
fn update_channel() -> &'static str {
    "mac"
}

#[cfg(not(target_os = "macos"))]
fn update_channel() -> &'static str {
    "pc"
}

fn fetch_latest(base: &str) -> Result<LatestInfo> {
    let base = normalize_base(base);
    if base.is_empty() {
        return Err(user_error(MSG_CHECK_FAILED, "empty update base URL"));
    }
    let endpoint = format!("{base}/api/update/latest?ch={}", update_channel());
    let agent = ureq::builder().timeout(CHECK_TIMEOUT).build();
    let response = agent
        .get(&endpoint)
        .call()
        .map_err(|error| user_error(MSG_CHECK_FAILED, format!("latest request failed: {error}")))?;
    let reader = response.into_reader().take(MAX_RESPONSE_BYTES + 1);
    let envelope: LatestEnvelope = serde_json::from_reader(reader).map_err(|error| {
        user_error(
            MSG_CHECK_FAILED,
            format!("invalid latest response: {error}"),
        )
    })?;

    if envelope.code != 0 {
        return Err(user_error(
            MSG_CHECK_FAILED,
            format!("latest API code={} msg={}", envelope.code, envelope.msg),
        ));
    }
    Ok(envelope.data.unwrap_or_default())
}

/// 同步检查更新，整体请求超时 10 秒。调用方可在后台线程执行。
pub fn check(base: impl AsRef<str>) -> Result<UpdateInfo> {
    let latest = fetch_latest(base.as_ref())?;
    let remote_version = latest.version.trim().to_string();
    let has_update = semver_greater(CURRENT_VERSION, &remote_version);
    update_log(format!(
        "check finished: current={CURRENT_VERSION} latest={remote_version} has_update={has_update}"
    ));
    Ok(UpdateInfo {
        has_update,
        version: remote_version,
        notes: latest.notes,
        current_version: CURRENT_VERSION.to_string(),
    })
}

fn resolve_download_url(base: &str, remote: &str) -> String {
    let base = normalize_base(base);
    let remote = remote.trim();
    if remote.starts_with("http://") || remote.starts_with("https://") {
        return remote.to_string();
    }
    if let Some(rest) = remote.strip_prefix("//") {
        let scheme = base.split("://").next().unwrap_or("http");
        return format!("{scheme}://{rest}");
    }
    if remote.starts_with('/') {
        format!("{base}{remote}")
    } else {
        format!("{base}/{remote}")
    }
}

fn normalize_sha256(expected: &str) -> Option<String> {
    let mut value = expected.trim();
    if let Some(rest) = value.strip_prefix("sha256:") {
        value = rest.trim();
    }
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

/// 下载、校验并解压更新包，同时定位平台所需文件。
///
/// `progress(downloaded, total)` 在下载过程中回调；total 为 0 表示服务器未提供长度。
/// 只有 `info.has_update == true` 且远端 URL、SHA256 完整时才会开始下载。
pub fn prepare(
    base: impl AsRef<str>,
    info: impl std::borrow::Borrow<UpdateInfo>,
    mut progress: impl FnMut(u64, u64),
) -> Result<PreparedUpdate> {
    let info = info.borrow();
    if !info.has_update {
        return Err(anyhow!(MSG_NOT_NEWER));
    }

    let base = normalize_base(base.as_ref());

    // 提前确认当前安装位置，避免下载完成后才发现无法原地更新。
    #[cfg(windows)]
    let current_exe = std::env::current_exe()
        .map_err(|error| user_error(MSG_PREPARE, format!("current_exe failed: {error}")))?;
    #[cfg(windows)]
    let agent_exe = current_exe
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("liyou-agent.exe");

    #[cfg(target_os = "macos")]
    let current_bundle = current_app_bundle().ok_or_else(|| {
        user_error(
            "请在应用程序文件夹中运行励联后再进行更新",
            "current executable is not inside a macOS .app bundle",
        )
    })?;

    let latest = fetch_latest(&base)?;
    let target_version = latest.version.trim().to_string();
    if target_version.is_empty() {
        return Err(user_error(
            MSG_INCOMPLETE,
            "latest response missing version",
        ));
    }
    if !semver_greater(CURRENT_VERSION, &target_version) {
        return Err(anyhow!(MSG_NOT_NEWER));
    }
    let remote_url = latest.url.trim();
    if remote_url.is_empty() {
        return Err(user_error(MSG_INCOMPLETE, "latest response missing URL"));
    }
    let expected_sha256 = normalize_sha256(&latest.sha256)
        .ok_or_else(|| user_error(MSG_INCOMPLETE, "latest response has invalid SHA256"))?;
    let download_url = resolve_download_url(&base, remote_url);

    let dir = update_dir();
    fs::create_dir_all(&dir).map_err(|error| {
        user_error(
            MSG_SAVE,
            format!("create update dir {} failed: {error}", dir.display()),
        )
    })?;
    let part_path = dir.join(PART_NAME);
    let zip_path = dir.join(PACKAGE_NAME);
    let stage = dir.join(STAGE_NAME);

    // 不沿用上一次的包或临时文件，避免旧包被误安装。
    remove_existing_path(&part_path)
        .map_err(|error| user_error(MSG_SAVE, format!("remove old part failed: {error}")))?;
    remove_existing_path(&zip_path)
        .map_err(|error| user_error(MSG_SAVE, format!("remove old package failed: {error}")))?;

    update_log(format!(
        "prepare start: current={CURRENT_VERSION} target={target_version}"
    ));
    if let Err(error) =
        download_and_hash(&download_url, &part_path, &expected_sha256, &mut progress)
    {
        let _ = fs::remove_file(&part_path);
        return Err(error);
    }

    fs::rename(&part_path, &zip_path).map_err(|error| {
        let _ = fs::remove_file(&part_path);
        user_error(
            MSG_SAVE,
            format!("rename downloaded package failed: {error}"),
        )
    })?;
    update_log("download and SHA256 verification succeeded");

    remove_existing_path(&stage)
        .map_err(|error| user_error(MSG_EXTRACT, format!("remove old stage failed: {error}")))?;
    fs::create_dir_all(&stage)
        .map_err(|error| user_error(MSG_EXTRACT, format!("create stage failed: {error}")))?;

    if let Err(error) = extract_zip(&zip_path, &stage) {
        let _ = remove_existing_path(&stage);
        return Err(user_error(
            MSG_EXTRACT,
            format!("extract failed: {error:#}"),
        ));
    }

    #[cfg(windows)]
    {
        let new_gui = find_entry(&stage, "LiYouP2P.exe", false)
            .map_err(|error| user_error(MSG_CONTENT, format!("find GUI failed: {error}")))?
            .ok_or_else(|| user_error(MSG_CONTENT, "package missing LiYouP2P.exe"))?;
        let new_agent = find_entry(&stage, "liyou-agent.exe", false)
            .map_err(|error| user_error(MSG_CONTENT, format!("find agent failed: {error}")))?
            .ok_or_else(|| user_error(MSG_CONTENT, "package missing liyou-agent.exe"))?;
        update_log(format!(
            "package ready: target={target_version} gui={} agent={}",
            new_gui.display(),
            new_agent.display()
        ));
        Ok(PreparedUpdate {
            target_version,
            windows: WindowsUpdatePaths {
                current_exe,
                agent_exe,
                new_gui,
                new_agent,
            },
        })
    }

    #[cfg(target_os = "macos")]
    {
        let new_bundle = find_entry(&stage, "LiLink.app", true)
            .map_err(|error| user_error(MSG_CONTENT, format!("find app bundle failed: {error}")))?
            .ok_or_else(|| user_error(MSG_CONTENT, "package missing LiLink.app"))?;
        update_log(format!(
            "package ready: target={target_version} app={}",
            new_bundle.display()
        ));
        Ok(PreparedUpdate {
            target_version,
            macos: MacUpdatePaths {
                current_bundle,
                new_bundle,
            },
        })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = stage;
        let _ = target_version;
        Err(user_error(
            "当前系统暂不支持自动更新，请重新安装最新版本",
            "unsupported update platform",
        ))
    }
}

fn download_and_hash(
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    progress: &mut impl FnMut(u64, u64),
) -> Result<()> {
    let agent = ureq::builder()
        .timeout_connect(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout_read(DOWNLOAD_READ_TIMEOUT)
        .timeout_write(DOWNLOAD_WRITE_TIMEOUT)
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|error| user_error(MSG_DOWNLOAD, format!("download request failed: {error}")))?;
    if response.status() != 200 {
        return Err(user_error(
            MSG_DOWNLOAD,
            format!("download HTTP status={}", response.status()),
        ));
    }
    let total = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if total > MAX_DOWNLOAD_BYTES {
        return Err(user_error(
            MSG_DOWNLOAD,
            "download exceeds 1 GiB limit according to Content-Length",
        ));
    }

    let mut input = response.into_reader().take(MAX_DOWNLOAD_BYTES + 1);
    let mut output = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(dest)
        .map_err(|error| user_error(MSG_SAVE, format!("create part file failed: {error}")))?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; COPY_BUFFER_SIZE];
    let mut downloaded = 0_u64;
    progress(0, total);

    loop {
        let count = input.read(&mut buf).map_err(|error| {
            user_error(MSG_DOWNLOAD, format!("read response body failed: {error}"))
        })?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buf[..count])
            .map_err(|error| user_error(MSG_SAVE, format!("write part file failed: {error}")))?;
        hasher.update(&buf[..count]);
        downloaded = downloaded.saturating_add(count as u64);
        if downloaded > MAX_DOWNLOAD_BYTES {
            return Err(user_error(
                MSG_DOWNLOAD,
                "download exceeds 1 GiB limit while reading response",
            ));
        }
        progress(downloaded, total);
    }
    output
        .flush()
        .map_err(|error| user_error(MSG_SAVE, format!("flush part file failed: {error}")))?;
    output
        .sync_all()
        .map_err(|error| user_error(MSG_SAVE, format!("sync part file failed: {error}")))?;
    drop(output);

    let actual = hex_lower(&hasher.finalize());
    if actual != expected_sha256 {
        let _ = fs::remove_file(dest);
        update_log(format!(
            "SHA256 mismatch: expected={expected_sha256} actual={actual}"
        ));
        return Err(anyhow!(MSG_HASH));
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// 将 zip 条目名转换为 stage 内的相对路径；拒绝绝对路径、盘符、UNC、
/// `..`、Windows 尾部点/空格归一化穿越以及 NUL/冒号。
fn safe_relative_path(name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.contains('\0') {
        return Err(invalid_path(name));
    }
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(invalid_path(name));
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return Err(invalid_path(name));
    }

    let mut relative = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part.contains(':') {
            return Err(invalid_path(name));
        }
        if part == ".."
            || part.ends_with('.')
            || part.ends_with(' ')
            || is_windows_reserved_name(part)
        {
            return Err(invalid_path(name));
        }
        relative.push(part);
    }

    if !relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(invalid_path(name));
    }
    Ok(relative)
}

fn is_windows_reserved_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part);
    if stem.eq_ignore_ascii_case("con") || stem.eq_ignore_ascii_case("nul") {
        return true;
    }
    if stem.len() == 4 && stem.as_bytes()[..3].eq_ignore_ascii_case(b"com") {
        return stem.as_bytes()[3].is_ascii_digit();
    }
    if stem.len() == 4 && stem.as_bytes()[..3].eq_ignore_ascii_case(b"lpt") {
        return stem.as_bytes()[3].is_ascii_digit();
    }
    false
}

fn invalid_path(name: &str) -> anyhow::Error {
    // 底层错误由调用方记录；这里不把包内路径当作面向用户文案。
    anyhow!("illegal archive entry path: {name}")
}

fn safe_join(stage: &Path, name: &str) -> Result<PathBuf> {
    let relative = safe_relative_path(name)?;
    let target = stage.join(relative);
    if !target.starts_with(stage) {
        anyhow::bail!("archive entry escapes extraction directory: {name}");
    }
    Ok(target)
}

fn extract_zip(zip_path: &Path, stage: &Path) -> Result<()> {
    extract_zip_with_limit(zip_path, stage, MAX_EXTRACTED_BYTES)
}

fn extract_zip_with_limit(zip_path: &Path, stage: &Path, max_bytes: u64) -> Result<()> {
    let file = File::open(zip_path).context("open zip failed")?;
    let mut archive = zip::ZipArchive::new(file).context("invalid zip archive")?;
    if archive.len() > MAX_ZIP_ENTRIES {
        anyhow::bail!("zip contains too many entries: {}", archive.len());
    }

    // 先检查所有路径和中央目录声明的总大小，再写第一个文件。
    let mut declared_total = 0_u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let target = safe_join(stage, entry.name())?;
        if target == stage && !entry.is_dir() {
            anyhow::bail!("file entry has empty path");
        }
        if !entry.is_dir() {
            declared_total = declared_total
                .checked_add(entry.size())
                .ok_or_else(|| anyhow!("uncompressed size overflow"))?;
            if declared_total > max_bytes {
                anyhow::bail!("zip declared uncompressed size exceeds extraction limit");
            }
        }
    }

    let mut extracted_total = 0_u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let target = safe_join(stage, entry.name())?;
        if target == stage {
            if entry.is_dir() {
                continue;
            }
            anyhow::bail!("file entry has empty path");
        }

        if entry.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }

        #[cfg(unix)]
        let unix_mode = entry.unix_mode();
        let mut output = File::create(&target)?;
        let remaining = max_bytes.saturating_sub(extracted_total);
        if remaining == 0 {
            anyhow::bail!("zip extracted size exceeds extraction limit");
        }
        let mut limited = entry.take(remaining.saturating_add(1));
        let written = io::copy(&mut limited, &mut output)?;
        if written > remaining {
            anyhow::bail!("zip actual extracted size exceeds extraction limit");
        }
        extracted_total = extracted_total.saturating_add(written);
        output.flush()?;
        drop(output);

        #[cfg(unix)]
        if let Some(mode) = unix_mode {
            // 屏蔽 setuid/setgid 等特殊位，只保留普通读写执行权限。
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode & 0o755))?;
        }
    }
    Ok(())
}

fn find_entry(root: &Path, wanted_name: &str, want_directory: bool) -> io::Result<Option<PathBuf>> {
    let mut children = Vec::new();
    for item in fs::read_dir(root)? {
        children.push(item?);
    }
    children.sort_by_key(|item| item.file_name());

    for item in children {
        let path = item.path();
        let file_type = item.file_type()?;
        let name_matches = item
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(wanted_name);
        if name_matches
            && file_type.is_dir() == want_directory
            && (want_directory || file_type.is_file())
        {
            return Ok(Some(path));
        }
        if file_type.is_dir() {
            if let Some(found) = find_entry(&path, wanted_name, want_directory)? {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

fn remove_existing_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn appended_path(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

use std::sync::atomic::{AtomicBool, Ordering};

static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn request_restart() {
    RESTART_REQUESTED.store(true, Ordering::SeqCst);
}

pub fn take_restart_requested() -> bool {
    RESTART_REQUESTED.swap(false, Ordering::SeqCst)
}

/// 升级重启助手：由新版主程序在退出前拉起，等待旧 PID 释放单实例后再启动界面。
pub fn run_restart_helper() -> bool {
    let args: Vec<String> = std::env::args().collect();
    let Some(position) = args.iter().position(|arg| arg == "--restart-helper") else {
        return false;
    };
    let Some(old_pid) = args.get(position + 1).and_then(|v| v.parse::<u32>().ok()) else {
        return true;
    };
    let Ok(exe) = std::env::current_exe() else {
        return true;
    };
    #[cfg(windows)]
    let mut exe = exe;
    #[cfg(windows)]
    if !exe.exists() {
        if let Some(parent) = exe.parent() {
            let replacement = parent.join("LiYouP2P.exe");
            if replacement.is_file() {
                exe = replacement;
            }
        }
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let mut exited = false;
            unsafe {
                let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, old_pid);
                if handle.is_null() {
                    exited = true;
                } else {
                    let mut code = 0_u32;
                    if GetExitCodeProcess(handle, &mut code) == 0 || code != STILL_ACTIVE as u32 {
                        exited = true;
                    }
                    CloseHandle(handle);
                }
            }
            if exited || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = old_pid;
        std::thread::sleep(Duration::from_millis(800));
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(bundle) = current_app_bundle() {
            let _ = std::process::Command::new("open").arg(bundle).spawn();
            return true;
        }
    }

    let mut command = std::process::Command::new(&exe);
    command.current_dir(exe.parent().unwrap_or_else(|| Path::new(".")));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let _ = command.spawn();
    true
}

/// 在主事件循环和 Agent 清理完成后调用。助手只等待旧 PID 退出并重新打开应用。
pub fn spawn_restart() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    #[cfg(windows)]
    let mut exe = exe;
    #[cfg(windows)]
    if !exe.exists() {
        if let Some(parent) = exe.parent() {
            let replacement = parent.join("LiYouP2P.exe");
            if replacement.is_file() {
                exe = replacement;
            }
        }
    }
    let mut command = std::process::Command::new(exe);
    command.arg("--restart-helper");
    command.arg(std::process::id().to_string());
    if let Ok(cwd) = std::env::current_dir() {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // 隐藏控制台，并脱离当前作业，避免终端结束时连带清理助手。
        command.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    let _ = command.spawn();
}

/// 安装已准备好的更新。不停止进程、不退出、不重启。
pub fn install(update: &PreparedUpdate) -> Result<()> {
    update_log(format!("install start: target={}", update.target_version));
    install_platform(update)?;
    update_log(format!(
        "install succeeded: target={}",
        update.target_version
    ));
    Ok(())
}

#[cfg(windows)]
fn install_platform(update: &PreparedUpdate) -> Result<()> {
    let paths = &update.windows;
    if !paths.new_gui.is_file() || !paths.new_agent.is_file() {
        return Err(user_error(
            MSG_CONTENT,
            "prepared update files disappeared before install",
        ));
    }
    let Some(program_dir) = paths.current_exe.parent() else {
        return Err(user_error(
            MSG_PREPARE,
            "current executable has no parent directory",
        ));
    };

    let gui_backup = appended_path(&paths.current_exe, ".old");
    let agent_backup = appended_path(&paths.agent_exe, ".old");
    let unique = std::process::id();
    let gui_temp = program_dir.join(format!(".lilink-gui-{unique}.new"));
    let agent_temp = program_dir.join(format!(".lilink-agent-{unique}.new"));

    // 先完整复制到同目录临时文件，避免复制中途失败时改动正在使用的版本。
    remove_existing_path(&gui_temp).ok();
    remove_existing_path(&agent_temp).ok();
    if let Err(error) = fs::copy(&paths.new_gui, &gui_temp) {
        let _ = remove_existing_path(&gui_temp);
        return Err(user_error(
            MSG_PREPARE,
            format!("copy new GUI to program dir failed: {error}"),
        ));
    }
    if let Err(error) = fs::copy(&paths.new_agent, &agent_temp) {
        let _ = remove_existing_path(&gui_temp);
        let _ = remove_existing_path(&agent_temp);
        return Err(user_error(
            MSG_PREPARE,
            format!("copy new agent to program dir failed: {error}"),
        ));
    }

    if let Err(error) = remove_existing_path(&gui_backup) {
        let _ = remove_existing_path(&gui_temp);
        let _ = remove_existing_path(&agent_temp);
        return Err(user_error(
            MSG_PREPARE,
            format!("remove old GUI backup failed: {error}"),
        ));
    }
    if let Err(error) = remove_existing_path(&agent_backup) {
        let _ = remove_existing_path(&gui_temp);
        let _ = remove_existing_path(&agent_temp);
        return Err(user_error(
            MSG_PREPARE,
            format!("remove old agent backup failed: {error}"),
        ));
    }

    let agent_existed = match fs::symlink_metadata(&paths.agent_exe) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            let _ = remove_existing_path(&gui_temp);
            let _ = remove_existing_path(&agent_temp);
            return Err(user_error(
                MSG_PREPARE,
                format!("inspect current agent failed: {error}"),
            ));
        }
    };

    let mut gui_moved = false;
    let mut agent_moved = false;
    let mut gui_installed = false;
    let mut agent_installed = false;

    let transaction = (|| -> Result<()> {
        fs::rename(&paths.current_exe, &gui_backup).context("backup current GUI failed")?;
        gui_moved = true;

        if agent_existed {
            fs::rename(&paths.agent_exe, &agent_backup).context("backup current agent failed")?;
            agent_moved = true;
        }

        fs::rename(&gui_temp, &paths.current_exe).context("install new GUI failed")?;
        gui_installed = true;
        fs::rename(&agent_temp, &paths.agent_exe).context("install new agent failed")?;
        agent_installed = true;
        Ok(())
    })();

    if let Err(error) = transaction {
        let mut rollback_ok = true;
        if agent_installed {
            rollback_ok &= remove_existing_path(&paths.agent_exe).is_ok();
        }
        if gui_installed {
            rollback_ok &= remove_existing_path(&paths.current_exe).is_ok();
        }
        if agent_moved {
            if let Err(rollback_error) = fs::rename(&agent_backup, &paths.agent_exe) {
                rollback_ok = false;
                update_log(format!("agent rollback failed: {rollback_error}"));
            }
        }
        if gui_moved {
            if let Err(rollback_error) = fs::rename(&gui_backup, &paths.current_exe) {
                rollback_ok = false;
                update_log(format!("GUI rollback failed: {rollback_error}"));
            }
        }
        let _ = remove_existing_path(&gui_temp);
        let _ = remove_existing_path(&agent_temp);

        let public = if rollback_ok {
            MSG_ROLLBACK_OK
        } else {
            MSG_ROLLBACK_FAILED
        };
        return Err(user_error(
            public,
            format!("Windows replacement failed: {error:#}; rollback_ok={rollback_ok}"),
        ));
    }

    // 旧 GUI 可能仍在运行，Windows 不允许立即删除；残留 .old 不影响新版本。
    if let Err(error) = remove_existing_path(&gui_backup) {
        update_log(format!("remove old GUI backup ignored: {error}"));
    }
    if let Err(error) = remove_existing_path(&agent_backup) {
        update_log(format!("remove old agent backup ignored: {error}"));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn current_app_bundle() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    for ancestor in executable.ancestors() {
        let is_app = ancestor
            .file_name()
            .map(|name| {
                name.to_string_lossy()
                    .to_ascii_lowercase()
                    .ends_with(".app")
            })
            .unwrap_or(false);
        if is_app && ancestor.is_dir() {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn install_platform(update: &PreparedUpdate) -> Result<()> {
    let paths = &update.macos;
    if !paths.new_bundle.is_dir() {
        return Err(user_error(
            MSG_CONTENT,
            "prepared app bundle disappeared before install",
        ));
    }
    let parent = paths
        .current_bundle
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let backup = appended_path(&paths.current_bundle, ".old");
    let file_name = paths
        .current_bundle
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("LiLink.app"))
        .to_string_lossy();
    let temp_bundle = parent.join(format!(".{file_name}.{}.new", std::process::id()));

    remove_existing_path(&temp_bundle).ok();
    copy_app_bundle(&paths.new_bundle, &temp_bundle).map_err(|error| {
        let _ = remove_existing_path(&temp_bundle);
        user_error(
            MSG_PREPARE,
            format!("copy new app bundle failed: {error:#}"),
        )
    })?;
    ensure_macos_executables(&temp_bundle).map_err(|error| {
        let _ = remove_existing_path(&temp_bundle);
        user_error(
            MSG_PREPARE,
            format!("set executable permissions failed: {error}"),
        )
    })?;

    if let Err(error) = remove_existing_path(&backup) {
        let _ = remove_existing_path(&temp_bundle);
        return Err(user_error(
            MSG_PREPARE,
            format!("remove old app backup failed: {error}"),
        ));
    }

    let mut moved_old = false;
    let result = (|| -> Result<()> {
        fs::rename(&paths.current_bundle, &backup).context("backup current app failed")?;
        moved_old = true;
        fs::rename(&temp_bundle, &paths.current_bundle).context("install new app failed")?;
        Ok(())
    })();

    if let Err(error) = result {
        let mut rollback_ok = true;
        if moved_old {
            let _ = remove_existing_path(&paths.current_bundle);
            if let Err(rollback_error) = fs::rename(&backup, &paths.current_bundle) {
                rollback_ok = false;
                update_log(format!("app rollback failed: {rollback_error}"));
            }
        }
        let _ = remove_existing_path(&temp_bundle);
        let public = if rollback_ok {
            MSG_ROLLBACK_OK
        } else {
            MSG_ROLLBACK_FAILED
        };
        return Err(user_error(
            public,
            format!("macOS replacement failed: {error:#}; rollback_ok={rollback_ok}"),
        ));
    }

    // 清除下载/解压链路可能继承的 quarantine；没有扩展属性时命令也会成功。
    if let Err(error) = std::process::Command::new("xattr")
        .arg("-cr")
        .arg(&paths.current_bundle)
        .status()
    {
        update_log(format!("xattr cleanup ignored: {error}"));
    }
    if let Err(error) = remove_existing_path(&backup) {
        update_log(format!("remove old app backup ignored: {error}"));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn copy_app_bundle(source: &Path, destination: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let src = entry.path();
        let dst = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            let target = fs::read_link(&src)?;
            std::os::unix::fs::symlink(target, &dst)?;
        } else if file_type.is_dir() {
            copy_app_bundle(&src, &dst)?;
        } else if file_type.is_file() {
            fs::copy(&src, &dst)?;
            let mode = fs::metadata(&src)?.permissions().mode() & 0o755;
            fs::set_permissions(&dst, fs::Permissions::from_mode(mode))?;
        }
        // 其他特殊文件在 .app 中不是必要内容，跳过。
    }
    let mode = fs::metadata(source)?.permissions().mode() & 0o755;
    fs::set_permissions(destination, fs::Permissions::from_mode(mode | 0o755))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_macos_executables(bundle: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let macos_dir = bundle.join("Contents").join("MacOS");
    if !macos_dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(macos_dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() {
            let mut permissions = fs::metadata(&path)?.permissions();
            permissions.set_mode(permissions.mode() | 0o755);
            fs::set_permissions(path, permissions)?;
        }
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn install_platform(_update: &PreparedUpdate) -> Result<()> {
    Err(anyhow!("当前系统暂不支持自动更新，请重新安装最新版本"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_matches_old_protocol() {
        assert!(semver_greater("1.1.12", "1.1.13"));
        assert!(semver_greater("1.1.9", "1.2.0"));
        assert!(semver_greater("1.9.9", "1.10.0"));
        assert!(semver_greater("1.1", "1.1.1"));
        assert!(!semver_greater("1.1.13", "1.1.13"));
        assert!(!semver_greater("1.1.13", "1.1.12"));
        assert!(!semver_greater("1.10.0", "1.9.9"));
    }

    #[test]
    fn semver_tolerates_prefixes_suffixes_and_invalid_parts() {
        assert!(semver_greater("v1.1.12", "V1.1.13"));
        assert!(semver_greater("1.1.12", "1.1.13-beta"));
        assert!(!semver_greater("1.1.13", "1.1.13-rc1"));
        assert!(semver_greater("garbage", "0.0.1"));
        assert!(!semver_greater("1.2.3", "1.x.9"));
        assert!(!semver_greater(
            "999999999999999999999",
            "999999999999999999998"
        ));
        assert!(semver_greater("1.1.12", "1.1.13"));
    }

    #[test]
    fn resolves_relative_and_absolute_download_urls() {
        let base = "https://example.test/";
        assert_eq!(
            resolve_download_url(base, "/update/a.zip"),
            "https://example.test/update/a.zip"
        );
        assert_eq!(
            resolve_download_url(base, "update/a.zip"),
            "https://example.test/update/a.zip"
        );
        assert_eq!(
            resolve_download_url(base, "https://cdn.test/a.zip?token=secret"),
            "https://cdn.test/a.zip?token=secret"
        );
        assert_eq!(
            resolve_download_url(base, "//cdn.test/a.zip"),
            "https://cdn.test/a.zip"
        );
    }

    #[test]
    fn accepts_safe_archive_paths() {
        let stage = Path::new("C:/ProgramData/LiYouP2P/update/stage");
        for name in [
            "LiYouP2P.exe",
            "liyou-agent.exe",
            "nested/LiYouP2P.exe",
            "./LiLink.app/Contents/MacOS/LiYouP2P",
            "folder//file.txt",
        ] {
            let path = safe_join(stage, name).unwrap();
            assert!(path.starts_with(stage), "{name}");
        }
    }

    #[test]
    fn rejects_traversal_absolute_and_windows_trickery() {
        let stage = Path::new("stage");
        for name in [
            "../LiYouP2P.exe",
            "a/../../liyou-agent.exe",
            "a/../b.exe",
            "/etc/passwd",
            "\\Windows\\system32\\evil.exe",
            "C:\\Windows\\evil.exe",
            "C:evil.exe",
            "\\\\server\\share\\evil.exe",
            ".../evil.exe",
            ".. /evil.exe",
            "a/.. /b.exe",
            "ADS.exe:stream",
            "nul",
            "CON.txt",
            "COM1",
            "lpt9.exe",
        ] {
            assert!(safe_join(stage, name).is_err(), "should reject: {name}");
        }
        assert!(safe_join(stage, "null.txt").is_ok());
    }

    #[test]
    fn sha256_validation_requires_full_hex_digest() {
        let valid = "A".repeat(64);
        assert_eq!(normalize_sha256(&valid), Some("a".repeat(64)));
        assert_eq!(
            normalize_sha256(&format!(" sha256:{valid} ")),
            Some("a".repeat(64))
        );
        assert_eq!(normalize_sha256("abc"), None);
        assert_eq!(normalize_sha256(&"z".repeat(64)), None);
        assert_eq!(normalize_sha256(""), None);
    }

    fn test_work_dir(name: &str) -> PathBuf {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("update-unit-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = remove_existing_path(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn write_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut archive = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            archive.start_file(*name, options).unwrap();
            archive.write_all(data).unwrap();
        }
        archive.finish().unwrap();
    }

    #[test]
    fn extracts_valid_zip_recursively() {
        let root = test_work_dir("valid-zip");
        let zip_path = root.join("valid.zip");
        let stage = root.join("stage");
        write_test_zip(
            &zip_path,
            &[
                ("LiYouP2P.exe", b"gui"),
                ("nested/liyou-agent.exe", b"agent"),
            ],
        );

        extract_zip(&zip_path, &stage).unwrap();
        assert_eq!(fs::read(stage.join("LiYouP2P.exe")).unwrap(), b"gui");
        assert_eq!(
            fs::read(stage.join("nested/liyou-agent.exe")).unwrap(),
            b"agent"
        );
        let _ = remove_existing_path(&root);
    }

    #[test]
    fn rejects_real_zip_traversal_before_writing() {
        let root = test_work_dir("traversal-zip");
        let zip_path = root.join("traversal.zip");
        let stage = root.join("stage");
        fs::create_dir_all(&stage).unwrap();
        write_test_zip(&zip_path, &[("../escape.txt", b"escape")]);

        assert!(extract_zip(&zip_path, &stage).is_err());
        assert!(!root.join("escape.txt").exists());
        let _ = remove_existing_path(&root);
    }

    #[test]
    fn rejects_zip_over_extraction_limit() {
        let root = test_work_dir("limited-zip");
        let zip_path = root.join("limited.zip");
        let stage = root.join("stage");
        write_test_zip(&zip_path, &[("big.bin", &[7_u8; 4096])]);

        let result = extract_zip_with_limit(&zip_path, &stage, 1024);
        assert!(result.is_err());
        let _ = remove_existing_path(&root);
    }

    #[test]
    fn splits_and_cleans_update_note_lines() {
        assert_eq!(
            note_lines("1. 修复安装问题\n2、优化托盘恢复\n· 界面细节"),
            vec!["修复安装问题", "优化托盘恢复", "界面细节"]
        );
        assert_eq!(
            note_lines("（1）第一条；(2) 第二条；第三条"),
            vec!["第一条", "第二条", "第三条"]
        );
        assert_eq!(note_lines("  \n"), vec!["修复已知问题，提升使用稳定性。"]);
        assert_eq!(note_lines("保留逗号，不拆句。"), vec!["保留逗号，不拆句。"]);
    }

    #[test]
    fn update_info_keeps_only_ui_fields() {
        let info = UpdateInfo {
            has_update: true,
            version: "1.1.13".into(),
            notes: "修复问题".into(),
            current_version: CURRENT_VERSION.into(),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("url"));
        assert!(!json.contains("sha256"));
        assert_eq!(info.current_version, env!("CARGO_PKG_VERSION"));
    }
}
