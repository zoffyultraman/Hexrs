//! Client application version parsing, GitHub Releases checker, and atomic in-app self-updater.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use crossbeam_channel::Sender;
use reqwest::header::{ACCEPT, USER_AGENT};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

pub const DEFAULT_RELEASES_API_URL: &str =
    "https://api.github.com/repos/zoffyultraman/Hexrs/releases?per_page=10";
pub const DEFAULT_RELEASES_PAGE_URL: &str = "https://github.com/zoffyultraman/Hexrs/releases";
const ENV_RELEASES_API_URL: &str = "HEXRS_RELEASES_API_URL";
const ENV_UPDATE_MIRROR_PREFIX: &str = "HEXRS_UPDATE_MIRROR_PREFIX";

const SELF_UPDATE_ASSET_EXE_ZST: &str = "Hexrs.exe.zst";
const SELF_UPDATE_ASSET_EXE: &str = "Hexrs.exe";
const SELF_UPDATE_BACKUP_SUFFIX: &str = ".old";
const SELF_UPDATE_STAGING_SUFFIX: &str = ".new";
const SELF_UPDATE_PROBE_FILE: &str = ".hexrs_update_probe";
const MAX_COMPRESSED_EXE_BYTES: u64 = 80 * 1024 * 1024;
const MAX_DECOMPRESSED_EXE_BYTES: u64 = 120 * 1024 * 1024;
const MIN_DECOMPRESSED_EXE_BYTES: usize = 1_000_000;
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(80);
const CHUNK_READ_TIMEOUT: Duration = Duration::from_secs(30);
const CHECKSUM_FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// Configuration for checking remote GitHub Releases for newer Hexrs client builds.
#[derive(Debug, Clone)]
pub struct AppUpdateConfig {
    pub releases_api_url: String,
    pub request_timeout_secs: u64,
    pub mirror_prefix: Option<String>,
}

impl Default for AppUpdateConfig {
    fn default() -> Self {
        Self {
            releases_api_url: DEFAULT_RELEASES_API_URL.to_owned(),
            request_timeout_secs: 10,
            mirror_prefix: None,
        }
    }
}

impl AppUpdateConfig {
    /// Builds `AppUpdateConfig` from `HEXRS_RELEASES_API_URL` and optional `HEXRS_UPDATE_MIRROR_PREFIX`.
    pub fn from_env() -> Self {
        let releases_api_url = std::env::var(ENV_RELEASES_API_URL)
            .ok()
            .map(|raw| raw.trim().to_owned())
            .filter(|trimmed| !trimmed.is_empty())
            .unwrap_or_else(|| DEFAULT_RELEASES_API_URL.to_owned());
        let mirror_prefix = std::env::var(ENV_UPDATE_MIRROR_PREFIX)
            .ok()
            .map(|raw| raw.trim().to_owned())
            .filter(|trimmed| trimmed.starts_with("https://"));
        Self {
            releases_api_url,
            request_timeout_secs: 10,
            mirror_prefix,
        }
    }
}

/// Outcome of comparing the running client version against published GitHub Releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppUpdateOutcome {
    UpToDate {
        current_version: String,
        latest_version: String,
        release_url: String,
    },
    UpdateAvailable {
        current_version: String,
        latest_version: String,
        release_url: String,
        download_url: Option<String>,
        exe_zst_url: Option<String>,
        sha256_url: Option<String>,
        is_prerelease: bool,
        published_at: String,
    },
}

/// Parameters required to download, verify, and atomically replace `Hexrs.exe`.
#[derive(Debug, Clone)]
pub struct SelfUpdateRequest {
    pub target_version: String,
    pub exe_zst_url: String,
    pub sha256_url: Option<String>,
    pub current_version: String,
    pub mirror_prefix: Option<String>,
    pub download_timeout_secs: u64,
}

/// Live progress events emitted by the background `Hexrs.exe` self-updater thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelfUpdateProgress {
    FetchingChecksums,
    Downloading {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying,
    Applying,
    ReadyToRelaunch {
        exe_path: PathBuf,
    },
    Failed(String),
}

/// Release maturity rank ordered from earliest pre-release to stable release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VersionChannel {
    Alpha = 1,
    Beta = 2,
    Rc = 3,
    Stable = 4,
}

/// Parsed semantic/channel application version with deterministic ordering.
///
/// Field declaration order defines `Ord`:
/// `(major, minor, patch, channel, prerelease_num, dev_commits_ahead)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ParsedAppVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub channel: VersionChannel,
    pub prerelease_num: u64,
    pub dev_commits_ahead: u64,
}

impl ParsedAppVersion {
    /// Returns the numeric `(major, minor, patch)` tuple without channel or dev-commit metadata.
    pub fn core_tuple(self) -> (u64, u64, u64) {
        (self.major, self.minor, self.patch)
    }

    /// Parses tags such as `alpha_0.0.4`, `alpha_0.0.4-12-g9fcc012`, `beta_0.1.0`, `rc_0.2.0`,
    /// `v0.1.0`, `0.1.0`, `v0.1.0-12-g9fcc012`, `v1.0.0-alpha.2`, `v1.0.0-beta.1`, `v1.0.0-rc.1`.
    pub fn parse(raw: &str) -> Option<Self> {
        let mut s = raw.trim();
        if s.is_empty() {
            return None;
        }

        // Strip optional trailing "-dirty" marker if present (UTF-8 boundary-safe).
        if s.len() > 6
            && s.get(s.len() - 6..)
                .map(|tail| tail.eq_ignore_ascii_case("-dirty"))
                .unwrap_or(false)
        {
            s = &s[..s.len() - 6];
        }

        // Strip optional `git describe` suffix: `-<commits>-g<hex>`.
        let mut dev_commits_ahead = 0u64;
        if let Some((before_g, g_part)) = s.rsplit_once('-') {
            if g_part.len() >= 2
                && (g_part.starts_with('g') || g_part.starts_with('G'))
                && g_part[1..].chars().all(|c| c.is_ascii_hexdigit())
            {
                if let Some((base, commits_str)) = before_g.rsplit_once('-') {
                    if let Ok(commits) = commits_str.parse::<u64>() {
                        dev_commits_ahead = commits;
                        s = base;
                    }
                }
            }
        }

        // Strip optional build metadata (`+...`).
        if let Some((before_plus, _)) = s.split_once('+') {
            s = before_plus;
        }

        let mut channel = VersionChannel::Stable;
        let lower_prefix = s.to_ascii_lowercase();
        if lower_prefix.starts_with("alpha_") || lower_prefix.starts_with("alpha-") {
            channel = VersionChannel::Alpha;
            s = &s[6..];
        } else if lower_prefix.starts_with("beta_") || lower_prefix.starts_with("beta-") {
            channel = VersionChannel::Beta;
            s = &s[5..];
        } else if lower_prefix.starts_with("rc_") || lower_prefix.starts_with("rc-") {
            channel = VersionChannel::Rc;
            s = &s[3..];
        }

        if s.starts_with('v') || s.starts_with('V') {
            s = &s[1..];
        }

        let (core_str, prerelease_str) = match s.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (s, None),
        };

        let parts: Vec<&str> = core_str.split('.').collect();
        if !(2..=3).contains(&parts.len()) {
            return None;
        }
        let major = parts[0].parse::<u64>().ok()?;
        let minor = parts[1].parse::<u64>().ok()?;
        let patch = if parts.len() == 3 {
            parts[2].parse::<u64>().ok()?
        } else {
            0
        };

        let mut prerelease_num = 0u64;
        if let Some(pre) = prerelease_str {
            let pre_lower = pre.trim().to_ascii_lowercase();
            let rest = if let Some(r) = pre_lower.strip_prefix("alpha") {
                channel = VersionChannel::Alpha;
                r
            } else if let Some(r) = pre_lower.strip_prefix("beta") {
                channel = VersionChannel::Beta;
                r
            } else if let Some(r) = pre_lower.strip_prefix("rc") {
                channel = VersionChannel::Rc;
                r
            } else {
                return None;
            };
            let num_str = rest.trim_start_matches(['.', '_', '-']);
            if !num_str.is_empty() {
                prerelease_num = num_str.parse::<u64>().ok()?;
            }
        }

        Some(Self {
            major,
            minor,
            patch,
            channel,
            prerelease_num,
            dev_commits_ahead,
        })
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    published_at: String,
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
}

fn is_stable_release(release: &GithubRelease, parsed: ParsedAppVersion) -> bool {
    !release.prerelease && parsed.channel == VersionChannel::Stable
}

fn evaluate_releases(releases: &[GithubRelease], current_version: &str) -> AppUpdateOutcome {
    let current_trimmed = current_version.trim();

    let mut best_stable: Option<(ParsedAppVersion, &GithubRelease)> = None;
    let mut best_prerelease: Option<(ParsedAppVersion, &GithubRelease)> = None;
    for release in releases {
        if release.draft {
            continue;
        }
        let Some(parsed) = ParsedAppVersion::parse(&release.tag_name) else {
            continue;
        };
        if is_stable_release(release, parsed) {
            if best_stable
                .as_ref()
                .map(|(best_ver, _)| parsed > *best_ver)
                .unwrap_or(true)
            {
                best_stable = Some((parsed, release));
            }
        } else if best_prerelease
            .as_ref()
            .map(|(best_ver, _)| parsed > *best_ver)
            .unwrap_or(true)
        {
            best_prerelease = Some((parsed, release));
        }
    }

    let cur_parsed = ParsedAppVersion::parse(current_trimmed);
    let current_is_stable = cur_parsed
        .map(|v| v.channel == VersionChannel::Stable)
        .unwrap_or(false);

    let selected = if current_is_stable {
        match best_stable {
            Some((sv, sr)) => Some((sv, sr, true)),
            None => {
                return AppUpdateOutcome::UpToDate {
                    current_version: current_trimmed.to_owned(),
                    latest_version: current_trimmed.to_owned(),
                    release_url: DEFAULT_RELEASES_PAGE_URL.to_owned(),
                };
            }
        }
    } else {
        match (best_stable, best_prerelease) {
            (Some((sv, sr)), Some((pv, pr))) => {
                let p_pub = pr.published_at.trim();
                let s_pub = sr.published_at.trim();
                if pv.core_tuple() > sv.core_tuple()
                    && !p_pub.is_empty()
                    && !s_pub.is_empty()
                    && p_pub > s_pub
                {
                    Some((pv, pr, false))
                } else {
                    Some((sv, sr, true))
                }
            }
            (Some((sv, sr)), None) => Some((sv, sr, true)),
            (None, Some((pv, pr))) => Some((pv, pr, false)),
            (None, None) => None,
        }
    };

    let Some((best_ver, best_release, target_is_stable)) = selected else {
        return AppUpdateOutcome::UpToDate {
            current_version: current_trimmed.to_owned(),
            latest_version: current_trimmed.to_owned(),
            release_url: DEFAULT_RELEASES_PAGE_URL.to_owned(),
        };
    };

    let latest_version = best_release.tag_name.trim().to_owned();
    let release_url = {
        let html = best_release.html_url.trim();
        if html.is_empty() {
            DEFAULT_RELEASES_PAGE_URL.to_owned()
        } else {
            html.to_owned()
        }
    };

    let is_newer = match cur_parsed {
        Some(cur_ver) => {
            if target_is_stable && cur_ver.channel != VersionChannel::Stable {
                best_ver >= cur_ver
                    || (cur_ver.channel == VersionChannel::Alpha
                        && cur_ver.major == 0
                        && cur_ver.minor == 0)
            } else {
                best_ver > cur_ver
            }
        }
        None => false,
    };

    if is_newer {
        let download_url = best_release
            .assets
            .iter()
            .find(|asset| {
                let url = asset.browser_download_url.trim();
                let name = asset.name.trim();
                !url.is_empty()
                    && (name.to_ascii_lowercase().ends_with(".zip")
                        || url.to_ascii_lowercase().ends_with(".zip"))
            })
            .map(|asset| asset.browser_download_url.trim().to_owned());

        let exe_zst_url = best_release
            .assets
            .iter()
            .find(|asset| {
                let url = asset.browser_download_url.trim();
                let name = asset.name.trim();
                url.starts_with("https://") && name.eq_ignore_ascii_case(SELF_UPDATE_ASSET_EXE_ZST)
            })
            .or_else(|| {
                best_release.assets.iter().find(|asset| {
                    let url = asset.browser_download_url.trim();
                    let name = asset.name.trim();
                    url.starts_with("https://")
                        && (name.to_ascii_lowercase().ends_with(".exe.zst")
                            || url.to_ascii_lowercase().ends_with(".exe.zst"))
                })
            })
            .map(|asset| asset.browser_download_url.trim().to_owned());

        let sha256_url = best_release
            .assets
            .iter()
            .find(|asset| {
                let url = asset.browser_download_url.trim();
                let name = asset.name.trim();
                url.starts_with("https://") && name.eq_ignore_ascii_case("SHA256SUMS.txt")
            })
            .or_else(|| {
                best_release.assets.iter().find(|asset| {
                    let url = asset.browser_download_url.trim();
                    let name_lower = asset.name.trim().to_ascii_lowercase();
                    url.starts_with("https://")
                        && name_lower.contains("sha256")
                        && name_lower.ends_with(".txt")
                })
            })
            .map(|asset| asset.browser_download_url.trim().to_owned());

        AppUpdateOutcome::UpdateAvailable {
            current_version: current_trimmed.to_owned(),
            latest_version,
            release_url,
            download_url,
            exe_zst_url,
            sha256_url,
            is_prerelease: !target_is_stable,
            published_at: best_release.published_at.trim().to_owned(),
        }
    } else {
        AppUpdateOutcome::UpToDate {
            current_version: current_trimmed.to_owned(),
            latest_version,
            release_url,
        }
    }
}

/// Async check against the configured GitHub Releases API endpoint.
pub async fn check_app_update_async(
    config: &AppUpdateConfig,
    current_version: &str,
) -> Result<AppUpdateOutcome> {
    let timeout = Duration::from_secs(config.request_timeout_secs.max(1));
    let http = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .context("failed to build app update reqwest client")?;

    let ua_version = {
        let trimmed = current_version.trim();
        if trimmed.is_empty() {
            "unknown"
        } else {
            trimmed
        }
    };
    let user_agent = format!("Hexrs/{ua_version}");

    let releases: Vec<GithubRelease> = http
        .get(&config.releases_api_url)
        .header(USER_AGENT, user_agent)
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .with_context(|| {
            format!(
                "failed to fetch GitHub releases from {}",
                config.releases_api_url
            )
        })?
        .error_for_status()
        .context("GitHub releases API returned error status")?
        .json()
        .await
        .context("failed to parse GitHub releases JSON")?;

    Ok(evaluate_releases(&releases, current_version))
}

/// Synchronous wrapper running `check_app_update_async` on a single-threaded Tokio runtime.
pub fn check_app_update(
    config: &AppUpdateConfig,
    current_version: &str,
) -> Result<AppUpdateOutcome> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to initialize tokio runtime for app update check")?;
    rt.block_on(check_app_update_async(config, current_version))
}

/// Spawns a background OS thread to check for newer client releases without blocking the UI thread.
pub fn spawn_app_update_check(
    config: AppUpdateConfig,
    current_version: String,
    tx: Sender<Result<AppUpdateOutcome>>,
) {
    if let Err(err) = thread::Builder::new()
        .name("hex-data-app-update".to_owned())
        .spawn(move || {
            let outcome = check_app_update(&config, &current_version);
            let _ = tx.send(outcome);
        })
    {
        debug!(error = %err, "failed to spawn background app update check thread");
    }
}

/// Removes leftover `Hexrs.exe.old` / `Hexrs.exe.new` files from a prior self-update on startup.
///
/// Spawns a lightweight background retry loop only when stale files actually exist, so normal
/// startups incur zero extra thread overhead while giving a just-exited old instance time to
/// release its NTFS executable handle.
pub fn cleanup_stale_self_update_files() {
    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    let backup_path = sibling_with_appended_suffix(&current_exe, SELF_UPDATE_BACKUP_SUFFIX);
    let staging_path = sibling_with_appended_suffix(&current_exe, SELF_UPDATE_STAGING_SUFFIX);
    if !backup_path.exists() && !staging_path.exists() {
        return;
    }

    if let Err(err) = thread::Builder::new()
        .name("hex-data-update-cleanup".to_owned())
        .spawn(move || {
            for attempt in 0..8 {
                let mut still_locked = false;
                for path in [&backup_path, &staging_path] {
                    if !path.exists() {
                        continue;
                    }
                    match fs::remove_file(path) {
                        Ok(()) => {
                            info!(path = %path.display(), "cleaned up stale self-update artifact");
                        }
                        Err(err) => {
                            still_locked = true;
                            debug!(
                                attempt,
                                path = %path.display(),
                                error = %err,
                                "deferred stale self-update cleanup; retrying"
                            );
                        }
                    }
                }
                if !still_locked {
                    break;
                }
                thread::sleep(Duration::from_millis(250));
            }
        })
    {
        warn!(error = %err, "failed to spawn self-update cleanup thread");
    }
}

/// Spawns a background OS thread to download, verify, and atomically replace `Hexrs.exe`.
pub fn spawn_self_update(request: SelfUpdateRequest, tx: Sender<SelfUpdateProgress>) {
    let tx_fail = tx.clone();
    if let Err(err) = thread::Builder::new()
        .name("hex-data-self-update".to_owned())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = tx.send(SelfUpdateProgress::Failed(format!(
                        "初始化更新运行时失败：{err}"
                    )));
                    return;
                }
            };
            if let Err(err) = rt.block_on(apply_self_update_async(&request, &tx)) {
                warn!(
                    target_version = %request.target_version,
                    error = %err,
                    "in-app self-update failed"
                );
                let _ = tx.send(SelfUpdateProgress::Failed(err.to_string()));
            }
        })
    {
        let _ = tx_fail.send(SelfUpdateProgress::Failed(format!(
            "启动后台更新线程失败：{err}"
        )));
    }
}

async fn apply_self_update_async(
    request: &SelfUpdateRequest,
    tx: &Sender<SelfUpdateProgress>,
) -> Result<()> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (request, tx);
        bail!("应用内一键热更新仅支持 Windows 客户端，请点击“网页下载”获取安装包");
    }

    #[cfg(target_os = "windows")]
    {
        let current_exe =
            std::env::current_exe().context("无法获取当前 Hexrs.exe 路径")?;
        let exe_dir = current_exe
            .parent()
            .context("无法解析 Hexrs.exe 所在目录")?;

        check_dir_writable(exe_dir)?;

        let exe_zst_url =
            apply_mirror_prefix(&request.exe_zst_url, request.mirror_prefix.as_deref())?;
        let sha256_url = match request.sha256_url.as_deref() {
            Some(raw) if !raw.trim().is_empty() => {
                Some(apply_mirror_prefix(raw, request.mirror_prefix.as_deref())?)
            }
            _ => None,
        };

        let ua_version = {
            let trimmed = request.current_version.trim();
            if trimmed.is_empty() {
                "unknown"
            } else {
                trimmed
            }
        };
        let user_agent = format!("Hexrs/{ua_version}");

        let total_timeout = Duration::from_secs(request.download_timeout_secs.max(180));
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(total_timeout)
            .build()
            .context("初始化更新 HTTP 客户端失败")?;

        let mut expected_zst_sha: Option<String> = None;
        let mut expected_exe_sha: Option<String> = None;
        if let Some(sums_url) = sha256_url {
            let _ = tx.send(SelfUpdateProgress::FetchingChecksums);
            let sums_text = http
                .get(&sums_url)
                .header(USER_AGENT, &user_agent)
                .timeout(CHECKSUM_FETCH_TIMEOUT)
                .send()
                .await
                .context("获取 SHA256SUMS.txt 校验文件失败，请检查网络连接")?
                .error_for_status()
                .context("SHA256SUMS.txt 返回异常状态码")?
                .text()
                .await
                .context("读取 SHA256SUMS.txt 内容失败")?;

            expected_zst_sha = parse_sha256sums_for_file(&sums_text, SELF_UPDATE_ASSET_EXE_ZST);
            expected_exe_sha = parse_sha256sums_for_file(&sums_text, SELF_UPDATE_ASSET_EXE);
            if expected_zst_sha.is_none() && expected_exe_sha.is_none() {
                bail!("SHA256SUMS.txt 缺少 Hexrs.exe.zst 校验摘要，已中止替换");
            }
        }

        let _ = tx.send(SelfUpdateProgress::Downloading {
            downloaded_bytes: 0,
            total_bytes: None,
        });

        let mut resp = http
            .get(&exe_zst_url)
            .header(USER_AGENT, &user_agent)
            .send()
            .await
            .context("连接 GitHub 下载更新包失败，请稍后重试或点击网页下载")?
            .error_for_status()
            .context("更新包下载接口返回异常状态码")?;

        let total_bytes = resp.content_length();
        if let Some(total) = total_bytes {
            if total > MAX_COMPRESSED_EXE_BYTES {
                bail!("更新包体积异常（超过安全上限），已中止下载");
            }
        }

        let initial_cap = total_bytes
            .map(|n| n.min(MAX_COMPRESSED_EXE_BYTES) as usize)
            .unwrap_or(6 * 1024 * 1024);
        let mut compressed = Vec::with_capacity(initial_cap);
        let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;

        loop {
            let next_chunk = tokio::time::timeout(CHUNK_READ_TIMEOUT, resp.chunk())
                .await
                .context("下载更新包超时（网络中断或速度过慢）")?
                .context("读取更新包数据流失败")?;
            let Some(chunk) = next_chunk else {
                break;
            };
            let new_len = compressed.len() as u64 + chunk.len() as u64;
            if new_len > MAX_COMPRESSED_EXE_BYTES {
                bail!("下载数据超过安全上限，已中止更新");
            }
            compressed.extend_from_slice(&chunk);
            if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                let _ = tx.send(SelfUpdateProgress::Downloading {
                    downloaded_bytes: compressed.len() as u64,
                    total_bytes,
                });
                last_emit = Instant::now();
            }
        }

        let _ = tx.send(SelfUpdateProgress::Downloading {
            downloaded_bytes: compressed.len() as u64,
            total_bytes: total_bytes.or(Some(compressed.len() as u64)),
        });

        let _ = tx.send(SelfUpdateProgress::Verifying);

        if let Some(expected) = expected_zst_sha.as_deref() {
            let actual = sha256_hex(&compressed);
            if !actual.eq_ignore_ascii_case(expected) {
                bail!("更新包 SHA-256 校验失败（文件可能损坏），已取消替换");
            }
        }

        let mut decoder = zstd::stream::Decoder::new(&compressed[..])
            .context("无法解析 Zstd 压缩流（下载内容可能不完整）")?;
        let mut decompressed = Vec::with_capacity(compressed.len().saturating_mul(2));
        decoder
            .by_ref()
            .take(MAX_DECOMPRESSED_EXE_BYTES + 1)
            .read_to_end(&mut decompressed)
            .context("解压 Hexrs.exe.zst 失败")?;

        if decompressed.len() as u64 > MAX_DECOMPRESSED_EXE_BYTES {
            bail!("解压后的主程序体积超过安全上限，已取消替换");
        }

        if let Some(expected) = expected_exe_sha.as_deref() {
            let actual = sha256_hex(&decompressed);
            if !actual.eq_ignore_ascii_case(expected) {
                bail!("解压后 Hexrs.exe 的 SHA-256 校验不匹配，已取消替换");
            }
        }

        validate_windows_pe_binary(&decompressed)?;

        let _ = tx.send(SelfUpdateProgress::Applying);
        replace_executable_atomically(&current_exe, &decompressed)?;

        info!(
            target_version = %request.target_version,
            exe = %current_exe.display(),
            bytes = decompressed.len(),
            "Hexrs.exe atomically replaced; signaling UI to relaunch"
        );
        let _ = tx.send(SelfUpdateProgress::ReadyToRelaunch {
            exe_path: current_exe,
        });
        Ok(())
    }
}

fn sibling_with_appended_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn apply_mirror_prefix(url: &str, mirror_prefix: Option<&str>) -> Result<String> {
    let trimmed_url = url.trim();
    if !trimmed_url.starts_with("https://") {
        bail!("拒绝使用非 HTTPS 更新地址");
    }
    let Some(raw_prefix) = mirror_prefix.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(trimmed_url.to_owned());
    };
    if !raw_prefix.starts_with("https://") {
        bail!("镜像前缀 HEXRS_UPDATE_MIRROR_PREFIX 必须以 https:// 开头");
    }
    if trimmed_url.starts_with(raw_prefix) {
        return Ok(trimmed_url.to_owned());
    }
    if raw_prefix.ends_with('/') {
        Ok(format!("{raw_prefix}{trimmed_url}"))
    } else {
        Ok(format!("{raw_prefix}/{trimmed_url}"))
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_sha256sums_for_file(content: &str, filename: &str) -> Option<String> {
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(rest) = parts.next().map(str::trim) else {
            continue;
        };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let candidate = rest.trim_start_matches('*').trim();
        let basename = candidate
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(candidate);
        if basename.eq_ignore_ascii_case(filename) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn validate_pe_header(bytes: &[u8]) -> Result<()> {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        bail!("更新文件缺少有效的 Windows 可执行文件头 (MZ)");
    }
    let pe_offset = u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
    let Some(pe_end) = pe_offset.checked_add(4) else {
        bail!("更新文件 PE 头偏移无效");
    };
    if pe_end > bytes.len() || &bytes[pe_offset..pe_end] != b"PE\0\0" {
        bail!("更新文件缺少有效的 Windows PE 签名");
    }
    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn validate_windows_pe_binary(bytes: &[u8]) -> Result<()> {
    validate_pe_header(bytes)?;
    if bytes.len() < MIN_DECOMPRESSED_EXE_BYTES {
        bail!(
            "更新程序体积过小（{} 字节），疑似不完整文件，已取消替换",
            bytes.len()
        );
    }
    if bytes.len() as u64 > MAX_DECOMPRESSED_EXE_BYTES {
        bail!("更新程序体积超过安全上限，已取消替换");
    }
    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn check_dir_writable(dir: &Path) -> Result<()> {
    let probe = dir.join(SELF_UPDATE_PROBE_FILE);
    match File::create(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            bail!("当前程序目录无写入权限，请右键托盘选择“以管理员身份重启”后再更新")
        }
        Err(err) => Err(err).with_context(|| format!("程序目录不可写：{}", dir.display())),
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn replace_executable_atomically(current_exe: &Path, new_bytes: &[u8]) -> Result<()> {
    let staging_path = sibling_with_appended_suffix(current_exe, SELF_UPDATE_STAGING_SUFFIX);
    let backup_path = sibling_with_appended_suffix(current_exe, SELF_UPDATE_BACKUP_SUFFIX);

    {
        let mut staging_file = File::create(&staging_path)
            .with_context(|| format!("无法创建临时更新文件 {}", staging_path.display()))?;
        if let Err(err) = staging_file
            .write_all(new_bytes)
            .and_then(|()| staging_file.sync_all())
        {
            drop(staging_file);
            let _ = fs::remove_file(&staging_path);
            return Err(err).context("写入临时更新文件失败（请检查磁盘空间）");
        }
    }

    if backup_path.exists() {
        if let Err(err) = fs::remove_file(&backup_path) {
            let _ = fs::remove_file(&staging_path);
            return Err(err).context("清理旧版本残留文件 Hexrs.exe.old 失败，请重启后再试");
        }
    }

    if let Err(err) = fs::rename(current_exe, &backup_path) {
        let _ = fs::remove_file(&staging_path);
        return Err(err).context("无法重命名当前 Hexrs.exe（可能被安全软件拦截或缺少写入权限）");
    }

    if let Err(err) = fs::rename(&staging_path, current_exe) {
        let _ = fs::rename(&backup_path, current_exe);
        let _ = fs::remove_file(&staging_path);
        return Err(err).context("替换新版本 Hexrs.exe 失败，已自动回滚至旧版本");
    }

    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_orders_channel_semver_and_git_describe_versions() {
        let chain = [
            "alpha_0.0.4",
            "alpha_0.0.4-12-g9fcc012",
            "alpha_0.0.5",
            "beta_0.1.0",
            "rc_0.1.0",
            "v0.1.0",
            "v0.1.0-12-g9fcc012",
            "rc_0.2.0",
            "v1.0.0-alpha.2",
            "v1.0.0-beta.1",
            "v1.0.0-rc.1",
            "v1.0.0",
        ];
        let parsed: Vec<ParsedAppVersion> = chain
            .iter()
            .map(|raw| {
                ParsedAppVersion::parse(raw)
                    .unwrap_or_else(|| panic!("expected version `{raw}` to parse"))
            })
            .collect();

        for window in parsed.windows(2) {
            assert!(
                window[0] < window[1],
                "expected {:?} < {:?}",
                window[0],
                window[1]
            );
        }

        // `0.1.0` equals `v0.1.0`.
        assert_eq!(
            ParsedAppVersion::parse("0.1.0"),
            ParsedAppVersion::parse("v0.1.0")
        );

        // Invalid / bare-SHA / non-ASCII strings return None without panicking.
        assert_eq!(ParsedAppVersion::parse(""), None);
        assert_eq!(ParsedAppVersion::parse("9fcc012"), None);
        assert_eq!(ParsedAppVersion::parse("manual"), None);
        assert_eq!(ParsedAppVersion::parse("版本v1.0"), None);
    }

    #[test]
    fn evaluate_releases_skips_drafts_picks_highest_version_and_extracts_zip_asset() {
        let json = r#"[
            {
                "tag_name": "v9.9.9",
                "html_url": "https://github.com/zoffyultraman/Hexrs/releases/tag/v9.9.9",
                "draft": true,
                "prerelease": false,
                "published_at": "2026-11-30T00:00:00Z",
                "assets": [
                    {"name": "Hexrs-v9.9.9.zip", "browser_download_url": "https://example.com/draft.zip"}
                ]
            },
            {
                "tag_name": "alpha_0.0.4",
                "html_url": "https://github.com/zoffyultraman/Hexrs/releases/tag/alpha_0.0.4",
                "draft": false,
                "prerelease": true,
                "published_at": "2026-11-28T00:00:00Z",
                "assets": []
            },
            {
                "tag_name": "alpha_0.0.5",
                "html_url": "https://github.com/zoffyultraman/Hexrs/releases/tag/alpha_0.0.5",
                "draft": false,
                "prerelease": true,
                "published_at": "2026-11-29T01:00:00Z",
                "assets": [
                    {"name": "SHA256SUMS.txt", "browser_download_url": "https://example.com/sums.txt"},
                    {"name": "Hexrs-alpha_0.0.5-windows-x86_64.zip", "browser_download_url": "https://example.com/Hexrs-alpha_0.0.5.zip"}
                ]
            },
            {
                "tag_name": "beta_0.0.5",
                "html_url": "https://github.com/zoffyultraman/Hexrs/releases/tag/beta_0.0.5",
                "draft": false,
                "prerelease": true,
                "published_at": "2026-11-29T02:00:00Z",
                "assets": [
                    {"name": "Hexrs-beta_0.0.5-windows-x86_64.zip", "browser_download_url": "https://example.com/Hexrs-beta_0.0.5.zip"},
                    {"name": "Hexrs.exe.zst", "browser_download_url": "https://example.com/Hexrs.exe.zst"},
                    {"name": "SHA256SUMS.txt", "browser_download_url": "https://example.com/SHA256SUMS.txt"}
                ]
            }
        ]"#;
        let releases: Vec<GithubRelease> = serde_json::from_str(json).expect("parse releases");

        // Older dev build ahead of alpha_0.0.4 sees beta_0.0.5 as highest non-draft update.
        let outcome = evaluate_releases(&releases, "alpha_0.0.4-12-g9fcc012");
        assert_eq!(
            outcome,
            AppUpdateOutcome::UpdateAvailable {
                current_version: "alpha_0.0.4-12-g9fcc012".to_owned(),
                latest_version: "beta_0.0.5".to_owned(),
                release_url: "https://github.com/zoffyultraman/Hexrs/releases/tag/beta_0.0.5"
                    .to_owned(),
                download_url: Some("https://example.com/Hexrs-beta_0.0.5.zip".to_owned()),
                exe_zst_url: Some("https://example.com/Hexrs.exe.zst".to_owned()),
                sha256_url: Some("https://example.com/SHA256SUMS.txt".to_owned()),
                is_prerelease: true,
                published_at: "2026-11-29T02:00:00Z".to_owned(),
            }
        );

        // Already on beta_0.0.5 (or newer v0.1.0) -> UpToDate.
        assert_eq!(
            evaluate_releases(&releases, "beta_0.0.5"),
            AppUpdateOutcome::UpToDate {
                current_version: "beta_0.0.5".to_owned(),
                latest_version: "beta_0.0.5".to_owned(),
                release_url: "https://github.com/zoffyultraman/Hexrs/releases/tag/beta_0.0.5"
                    .to_owned(),
            }
        );

        // Empty release list safely falls back to UpToDate with default releases page URL.
        assert_eq!(
            evaluate_releases(&[], "alpha_0.0.4"),
            AppUpdateOutcome::UpToDate {
                current_version: "alpha_0.0.4".to_owned(),
                latest_version: "alpha_0.0.4".to_owned(),
                release_url: DEFAULT_RELEASES_PAGE_URL.to_owned(),
            }
        );
    }

    #[test]
    fn stable_v0_0_1_supersedes_legacy_alpha_0_0_4_and_never_downgrades_stable() {
        let make_rel = |tag: &str, prerelease: bool, published_at: &str| GithubRelease {
            tag_name: tag.to_owned(),
            html_url: format!("https://github.com/zoffyultraman/Hexrs/releases/tag/{tag}"),
            draft: false,
            prerelease,
            published_at: published_at.to_owned(),
            assets: vec![GithubReleaseAsset {
                name: format!("Hexrs-{tag}-windows-x86_64.zip"),
                browser_download_url: format!("https://example.com/Hexrs-{tag}.zip"),
            }],
        };

        // 1. [v0.0.1 (stable, 2026-11-29), alpha_0.0.4 (prerelease, 2026-11-26)]
        let stable_and_legacy_alpha = vec![
            make_rel("v0.0.1", false, "2026-11-29T10:00:00Z"),
            make_rel("alpha_0.0.4", true, "2026-11-26T10:00:00Z"),
        ];
        assert_eq!(
            evaluate_releases(&stable_and_legacy_alpha, "v0.0.1"),
            AppUpdateOutcome::UpToDate {
                current_version: "v0.0.1".to_owned(),
                latest_version: "v0.0.1".to_owned(),
                release_url: "https://github.com/zoffyultraman/Hexrs/releases/tag/v0.0.1"
                    .to_owned(),
            }
        );
        assert_eq!(
            evaluate_releases(&stable_and_legacy_alpha, "v0.0.1-5-g1234567"),
            AppUpdateOutcome::UpToDate {
                current_version: "v0.0.1-5-g1234567".to_owned(),
                latest_version: "v0.0.1".to_owned(),
                release_url: "https://github.com/zoffyultraman/Hexrs/releases/tag/v0.0.1"
                    .to_owned(),
            }
        );
        for legacy_cur in ["alpha_0.0.4", "alpha_0.0.4-12-g9fcc012"] {
            assert_eq!(
                evaluate_releases(&stable_and_legacy_alpha, legacy_cur),
                AppUpdateOutcome::UpdateAvailable {
                    current_version: legacy_cur.to_owned(),
                    latest_version: "v0.0.1".to_owned(),
                    release_url: "https://github.com/zoffyultraman/Hexrs/releases/tag/v0.0.1"
                        .to_owned(),
                    download_url: Some("https://example.com/Hexrs-v0.0.1.zip".to_owned()),
                    exe_zst_url: None,
                    sha256_url: None,
                    is_prerelease: false,
                    published_at: "2026-11-29T10:00:00Z".to_owned(),
                }
            );
        }

        // 2. Only [alpha_0.0.4 (prerelease)] (no stable published yet) -> stable v0.0.1 stays UpToDate.
        let alpha_only = vec![make_rel("alpha_0.0.4", true, "2026-11-26T10:00:00Z")];
        assert_eq!(
            evaluate_releases(&alpha_only, "v0.0.1"),
            AppUpdateOutcome::UpToDate {
                current_version: "v0.0.1".to_owned(),
                latest_version: "v0.0.1".to_owned(),
                release_url: DEFAULT_RELEASES_PAGE_URL.to_owned(),
            }
        );

        // 3. [beta_0.0.2 (prerelease, 2026-12-01), v0.0.1 (stable, 2026-11-29)]
        let newer_beta_and_stable = vec![
            make_rel("beta_0.0.2", true, "2026-12-01T10:00:00Z"),
            make_rel("v0.0.1", false, "2026-11-29T10:00:00Z"),
        ];
        assert_eq!(
            evaluate_releases(&newer_beta_and_stable, "v0.0.1"),
            AppUpdateOutcome::UpToDate {
                current_version: "v0.0.1".to_owned(),
                latest_version: "v0.0.1".to_owned(),
                release_url: "https://github.com/zoffyultraman/Hexrs/releases/tag/v0.0.1"
                    .to_owned(),
            }
        );
        assert_eq!(
            evaluate_releases(&newer_beta_and_stable, "beta_0.0.2"),
            AppUpdateOutcome::UpToDate {
                current_version: "beta_0.0.2".to_owned(),
                latest_version: "beta_0.0.2".to_owned(),
                release_url: "https://github.com/zoffyultraman/Hexrs/releases/tag/beta_0.0.2"
                    .to_owned(),
            }
        );

        // 4. [v0.0.2 (stable, 2026-12-02), v0.0.1 (stable, 2026-11-29), alpha_0.0.4]
        let two_stables_and_alpha = vec![
            make_rel("v0.0.2", false, "2026-12-02T10:00:00Z"),
            make_rel("v0.0.1", false, "2026-11-29T10:00:00Z"),
            make_rel("alpha_0.0.4", true, "2026-11-26T10:00:00Z"),
        ];
        assert_eq!(
            evaluate_releases(&two_stables_and_alpha, "v0.0.1"),
            AppUpdateOutcome::UpdateAvailable {
                current_version: "v0.0.1".to_owned(),
                latest_version: "v0.0.2".to_owned(),
                release_url: "https://github.com/zoffyultraman/Hexrs/releases/tag/v0.0.2"
                    .to_owned(),
                download_url: Some("https://example.com/Hexrs-v0.0.2.zip".to_owned()),
                exe_zst_url: None,
                sha256_url: None,
                is_prerelease: false,
                published_at: "2026-12-02T10:00:00Z".to_owned(),
            }
        );
    }

    #[test]
    fn parses_sha256sums_validates_pe_header_and_mirror_prefix() {
        let sums = "\
# Hexrs release checksums
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  Hexrs.exe.zst
BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB *dist/Hexrs.exe
not-a-valid-hash  Hexrs.zip
";
        assert_eq!(
            parse_sha256sums_for_file(sums, "Hexrs.exe.zst"),
            Some("a".repeat(64))
        );
        assert_eq!(
            parse_sha256sums_for_file(sums, "hexrs.exe"),
            Some("b".repeat(64))
        );
        assert_eq!(parse_sha256sums_for_file(sums, "Hexrs.zip"), None);

        // Valid minimal MZ + PE header passes `validate_pe_header`, fails min-size check.
        let mut fake_pe = vec![0u8; 0x90];
        fake_pe[0..2].copy_from_slice(b"MZ");
        fake_pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        fake_pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        assert!(validate_pe_header(&fake_pe).is_ok());
        assert!(validate_windows_pe_binary(&fake_pe).is_err());

        // HTML error page fails PE header validation.
        assert!(validate_pe_header(b"<html>502 Bad Gateway</html>").is_err());

        // Mirror prefix validation and formatting.
        assert_eq!(
            apply_mirror_prefix(
                "https://github.com/zoffyultraman/Hexrs/releases/download/v0.0.5/Hexrs.exe.zst",
                Some("https://gh-proxy.com")
            )
            .expect("valid mirror"),
            "https://gh-proxy.com/https://github.com/zoffyultraman/Hexrs/releases/download/v0.0.5/Hexrs.exe.zst"
        );
        assert!(apply_mirror_prefix("http://insecure.example/Hexrs.exe.zst", None).is_err());
        assert!(
            apply_mirror_prefix("https://example.com/a.zst", Some("http://bad-proxy")).is_err()
        );

        // Appending suffixes preserves `.exe` stem cleanly.
        assert_eq!(
            sibling_with_appended_suffix(Path::new("Hexrs.exe"), ".old"),
            PathBuf::from("Hexrs.exe.old")
        );
    }
}
