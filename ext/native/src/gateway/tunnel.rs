use crate::{
    process::{Cancellation, ProcessTree},
    state::now,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fmt,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    sync::watch,
    task::JoinHandle,
    time,
};
use url::Url;
use uuid::Uuid;

const CLOUDFLARED_BIN_NAME: &str = if cfg!(windows) {
    "cloudflared.exe"
} else {
    "cloudflared"
};
const GITHUB_LATEST_DOWNLOAD_BASE: &str =
    "https://github.com/cloudflare/cloudflared/releases/latest/download";
const MAX_TUNNEL_TOKEN_BYTES: usize = 4096;
const MAX_DOWNLOAD_BYTES: u64 = 150 * 1024 * 1024;
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const TAR_EXTRACT_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_STDERR_LINE_BYTES: usize = 16 * 1024;
const MAX_ERROR_SUMMARY_CHARS: usize = 240;
const FATAL_TOKEN_ERROR_MESSAGE: &str = "Tunnel Token 无效或已被吊销，请检查并重新配置";

#[allow(dead_code)]
pub(super) fn managed_binary_path(state_dir: &Path) -> PathBuf {
    state_dir.join("bin").join(CLOUDFLARED_BIN_NAME)
}

#[allow(dead_code)]
pub(super) fn normalize_tunnel_domain(input: &str) -> Result<String> {
    let trimmed = input.trim();
    ensure!(!trimmed.is_empty(), "请输入 Tunnel 域名");
    ensure!(
        !trimmed.chars().any(|c| c.is_whitespace() || c.is_control()),
        "Tunnel 域名格式无效"
    );

    let url = if trimmed.contains("://") {
        let parsed = Url::parse(trimmed).map_err(|_| anyhow!("Tunnel 域名格式无效"))?;
        ensure!(
            matches!(parsed.scheme(), "https" | "wss"),
            "Tunnel 域名仅支持 https/wss 或纯域名"
        );
        parsed
    } else {
        ensure!(!trimmed.contains(':'), "Tunnel 域名不能包含端口或协议前缀");
        Url::parse(&format!("https://{trimmed}")).map_err(|_| anyhow!("Tunnel 域名格式无效"))?
    };

    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && matches!(url.path(), "" | "/" | "/ws"),
        "Tunnel 域名不能包含端口、凭据或多余路径"
    );

    let Some(url::Host::Domain(raw_host)) = url.host() else {
        bail!("Tunnel 域名必须是有效域名，不能使用 IP 地址");
    };
    let domain = raw_host.strip_suffix('.').unwrap_or(raw_host);
    ensure!(
        !domain.is_empty()
            && domain.len() <= 253
            && !domain.ends_with('.')
            && domain != "localhost"
            && !domain.ends_with(".localhost"),
        "Tunnel 域名格式无效"
    );

    let labels: Vec<&str> = domain.split('.').collect();
    ensure!(labels.len() >= 2, "Tunnel 域名必须包含完整后缀");
    for label in &labels {
        ensure!(
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-'),
            "Tunnel 域名格式无效"
        );
    }
    let tld = labels.last().expect("labels length >= 2");
    ensure!(
        tld.len() >= 2 && tld.bytes().any(|b| b.is_ascii_alphabetic()),
        "Tunnel 域名后缀无效"
    );

    Ok(domain.to_owned())
}

#[allow(dead_code)]
pub(super) fn validate_tunnel_token(token: &str) -> Result<String> {
    let trimmed = token.trim();
    ensure!(!trimmed.is_empty(), "请输入 Tunnel Token");
    ensure!(
        trimmed.len() <= MAX_TUNNEL_TOKEN_BYTES
            && !trimmed.chars().any(|c| c.is_whitespace() || c.is_control()),
        "Tunnel Token 格式无效"
    );

    let mut decoded = STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .map_err(|_| anyhow!("Tunnel Token Base64 解码失败"))?;
    let parsed = serde_json::from_slice::<Value>(&decoded);
    decoded.fill(0);

    let value = parsed.map_err(|_| anyhow!("Tunnel Token 不是有效的 JSON 对象"))?;
    let Some(obj) = value.as_object() else {
        bail!("Tunnel Token 不是有效的 JSON 对象");
    };
    for key in ["a", "s", "t"] {
        let valid = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|v| !v.is_empty() && !v.chars().any(char::is_control));
        ensure!(valid, "Tunnel Token 缺少有效的 {key} 字段");
    }

    Ok(trimmed.to_owned())
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum CloudflaredBinarySource {
    Custom,
    Managed,
    Path,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudflaredBinaryStatus {
    pub installed: bool,
    pub source: Option<CloudflaredBinarySource>,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub error: Option<String>,
}

fn parse_cloudflared_version(output: &str) -> Option<String> {
    let line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if let Some(pos) = tokens
        .iter()
        .position(|t| t.eq_ignore_ascii_case("version"))
        && let Some(raw) = tokens.get(pos + 1)
    {
        let ver = raw.trim_end_matches([',', ';']);
        if !ver.is_empty() {
            return Some(ver.to_owned());
        }
    }
    if tokens.len() == 1 {
        let candidate = tokens[0];
        let digits = candidate.strip_prefix('v').unwrap_or(candidate);
        if digits.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            return Some(candidate.to_owned());
        }
    }
    None
}

async fn probe_cloudflared_version(path: &Path) -> Result<String> {
    probe_cloudflared_version_with_timeout(path, VERSION_PROBE_TIMEOUT).await
}

async fn probe_cloudflared_version_with_timeout(path: &Path, timeout: Duration) -> Result<String> {
    ensure!(path.is_file(), "文件不存在");
    let cancel = Cancellation::default();
    let mut cmd = Command::new(path);
    cmd.arg("--version");
    let (child, pipes) = ProcessTree::spawn(cmd, Stdio::null(), &cancel)
        .await
        .context("无法启动 cloudflared --version")?;

    let (status, (stdout, stderr)) = {
        let probe = child.finish(&cancel, async {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut out_reader = pipes.stdout.take(64 * 1024);
            let mut err_reader = pipes.stderr.take(64 * 1024);
            tokio::try_join!(
                out_reader.read_to_end(&mut stdout),
                err_reader.read_to_end(&mut stderr),
            )?;
            Ok((stdout, stderr))
        });
        tokio::pin!(probe);

        match time::timeout(timeout, &mut probe).await {
            Ok(res) => res?,
            Err(_) => {
                cancel.cancel();
                let _ = probe.await;
                bail!("cloudflared --version 探活超时");
            }
        }
    };

    ensure!(
        status.success(),
        "cloudflared --version 退出码 {}",
        status.code().unwrap_or(-1)
    );
    let stdout_text = String::from_utf8_lossy(&stdout);
    let stderr_text = String::from_utf8_lossy(&stderr);
    parse_cloudflared_version(&stdout_text)
        .or_else(|| parse_cloudflared_version(&stderr_text))
        .context("无法解析 cloudflared 版本号")
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        path.is_file()
            && CString::new(path.as_os_str().as_bytes()).is_ok_and(|cpath| {
                // SAFETY: cpath is a live, NUL-terminated pathname.
                unsafe { libc::access(cpath.as_ptr(), libc::X_OK) == 0 }
            })
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn path_candidates(path_env: Option<&OsStr>) -> Vec<PathBuf> {
    let Some(path_env) = path_env else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        #[cfg(windows)]
        let names = ["cloudflared.exe", "cloudflared.cmd", "cloudflared.bat"];
        #[cfg(not(windows))]
        let names = ["cloudflared"];
        for name in names {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                out.push(std::path::absolute(&candidate).unwrap_or(candidate));
            }
        }
    }
    out
}

async fn resolve_cloudflared_with<F, Fut>(
    state_dir: &Path,
    custom_path: Option<&Path>,
    path_env: Option<&OsStr>,
    mut probe: F,
) -> CloudflaredBinaryStatus
where
    F: FnMut(PathBuf) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let mut first_error: Option<String> = None;

    let custom = custom_path.filter(|p| {
        p.to_str()
            .map_or(!p.as_os_str().is_empty(), |s| !s.trim().is_empty())
    });
    if let Some(custom) = custom {
        let resolved = std::path::absolute(custom).unwrap_or_else(|_| custom.to_path_buf());
        match probe(resolved.clone()).await {
            Ok(version) => {
                return CloudflaredBinaryStatus {
                    installed: true,
                    source: Some(CloudflaredBinarySource::Custom),
                    path: Some(resolved),
                    version: Some(version),
                    error: None,
                };
            }
            Err(err) => {
                first_error = Some(format!("自定义 cloudflared 不可用: {err}"));
            }
        }
    }

    let managed = managed_binary_path(state_dir);
    if managed.is_file() {
        let resolved = std::path::absolute(&managed).unwrap_or(managed);
        match probe(resolved.clone()).await {
            Ok(version) => {
                return CloudflaredBinaryStatus {
                    installed: true,
                    source: Some(CloudflaredBinarySource::Managed),
                    path: Some(resolved),
                    version: Some(version),
                    error: None,
                };
            }
            Err(err) => {
                first_error.get_or_insert_with(|| format!("托管 cloudflared 不可用: {err}"));
            }
        }
    }

    for candidate in path_candidates(path_env) {
        match probe(candidate.clone()).await {
            Ok(version) => {
                return CloudflaredBinaryStatus {
                    installed: true,
                    source: Some(CloudflaredBinarySource::Path),
                    path: Some(candidate),
                    version: Some(version),
                    error: None,
                };
            }
            Err(err) => {
                first_error.get_or_insert_with(|| format!("PATH 中的 cloudflared 不可用: {err}"));
            }
        }
    }

    CloudflaredBinaryStatus {
        installed: false,
        source: None,
        path: None,
        version: None,
        error: first_error,
    }
}

#[allow(dead_code)]
pub(super) async fn resolve_cloudflared(
    state_dir: &Path,
    custom_path: Option<&Path>,
) -> CloudflaredBinaryStatus {
    let path_env = std::env::var_os("PATH");
    resolve_cloudflared_with(
        state_dir,
        custom_path,
        path_env.as_deref(),
        |path| async move { probe_cloudflared_version(&path).await },
    )
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssetKind {
    RawBinary,
    TgzArchive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReleaseAsset {
    filename: &'static str,
    kind: AssetKind,
}

fn release_asset_for(os: &str, arch: &str) -> Result<ReleaseAsset> {
    match (os, arch) {
        ("windows", "x86_64" | "aarch64") => Ok(ReleaseAsset {
            filename: "cloudflared-windows-amd64.exe",
            kind: AssetKind::RawBinary,
        }),
        ("windows", "x86") => Ok(ReleaseAsset {
            filename: "cloudflared-windows-386.exe",
            kind: AssetKind::RawBinary,
        }),
        ("linux", "x86_64") => Ok(ReleaseAsset {
            filename: "cloudflared-linux-amd64",
            kind: AssetKind::RawBinary,
        }),
        ("linux", "aarch64") => Ok(ReleaseAsset {
            filename: "cloudflared-linux-arm64",
            kind: AssetKind::RawBinary,
        }),
        ("linux", "x86") => Ok(ReleaseAsset {
            filename: "cloudflared-linux-386",
            kind: AssetKind::RawBinary,
        }),
        ("linux", "arm") => Ok(ReleaseAsset {
            filename: "cloudflared-linux-arm",
            kind: AssetKind::RawBinary,
        }),
        ("macos", "aarch64") => Ok(ReleaseAsset {
            filename: "cloudflared-darwin-arm64.tgz",
            kind: AssetKind::TgzArchive,
        }),
        ("macos", "x86_64") => Ok(ReleaseAsset {
            filename: "cloudflared-darwin-amd64.tgz",
            kind: AssetKind::TgzArchive,
        }),
        _ => bail!("当前平台 ({os}/{arch}) 暂不支持自动下载 cloudflared"),
    }
}

fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

fn validate_download_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).context("cloudflared 下载地址无效")?;
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "cloudflared 下载地址不允许包含凭据"
    );
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && is_loopback_url(&url)),
        "cloudflared 下载地址必须使用 HTTPS"
    );
    Ok(url)
}

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("temp file guard active")
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn download_url_to_file(url: &Url, dest: &Path) -> Result<()> {
    let is_loopback = is_loopback_url(url);
    let mut builder = ureq::AgentBuilder::new()
        .redirects(5)
        .timeout_connect(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout_read(DOWNLOAD_READ_TIMEOUT);
    if !is_loopback {
        builder = builder.https_only(true);
    }
    let response = match builder
        .build()
        .get(url.as_str())
        .set("User-Agent", "Avalonz-Workbench")
        .call()
    {
        Ok(resp) => resp,
        Err(ureq::Error::Status(code, _)) => bail!("下载 cloudflared 返回 HTTP {code}"),
        Err(err) => bail!("下载 cloudflared 失败: {err}"),
    };
    ensure!(
        response.status() == 200,
        "下载 cloudflared 返回 HTTP {}",
        response.status()
    );

    let expected_len = match response.header("Content-Length") {
        Some(raw) => {
            let len: u64 = raw.trim().parse().context("下载响应 Content-Length 无效")?;
            ensure!(len > 0, "下载内容为空");
            ensure!(len <= MAX_DOWNLOAD_BYTES, "cloudflared 下载包体积超出上限");
            Some(len)
        }
        None => None,
    };

    let mut file = File::create_new(dest).context("创建 cloudflared 临时文件失败")?;
    let mut limited = response.into_reader().take(MAX_DOWNLOAD_BYTES + 1);
    let written = io::copy(&mut limited, &mut file).context("写入 cloudflared 临时文件失败")?;
    ensure!(written > 0, "下载内容为空");
    ensure!(
        written <= MAX_DOWNLOAD_BYTES,
        "cloudflared 下载包体积超出上限"
    );
    if let Some(expected) = expected_len {
        ensure!(written == expected, "cloudflared 下载不完整");
    }
    file.sync_all().context("刷盘 cloudflared 临时文件失败")?;
    Ok(())
}

async fn extract_tgz_cloudflared(archive: &Path, bin_dir: &Path, staged: &Path) -> Result<()> {
    let extract_dir = tempfile::Builder::new()
        .prefix(".cloudflared-extract-")
        .tempdir_in(bin_dir)
        .context("创建 cloudflared 解压目录失败")?;
    let cancel = Cancellation::default();
    let mut cmd = Command::new("tar");
    cmd.arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(extract_dir.path());
    let (child, pipes) = ProcessTree::spawn(cmd, Stdio::null(), &cancel)
        .await
        .context("无法启动 tar 解压 cloudflared")?;

    let (status, stderr) = {
        let extract = child.finish(&cancel, async {
            let mut stderr = Vec::new();
            let mut err_reader = pipes.stderr.take(32 * 1024);
            tokio::try_join!(io_drain(pipes.stdout), err_reader.read_to_end(&mut stderr),)?;
            Ok(stderr)
        });
        tokio::pin!(extract);

        match time::timeout(TAR_EXTRACT_TIMEOUT, &mut extract).await {
            Ok(res) => res?,
            Err(_) => {
                cancel.cancel();
                let _ = extract.await;
                bail!("解压 cloudflared 归档超时");
            }
        }
    };
    ensure!(
        status.success(),
        "解压 cloudflared 归档失败: {}",
        String::from_utf8_lossy(&stderr).trim()
    );

    let extracted = extract_dir.path().join(CLOUDFLARED_BIN_NAME);
    let meta = fs::symlink_metadata(&extracted).context("归档中缺少 cloudflared 可执行文件")?;
    ensure!(
        meta.file_type().is_file(),
        "归档中的 cloudflared 不是常规文件"
    );
    fs::rename(&extracted, staged).context("暂存解压后的 cloudflared 失败")?;
    Ok(())
}

#[cfg(windows)]
fn sweep_old_backups(bin_dir: &Path) {
    let Ok(entries) = fs::read_dir(bin_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|s| s.starts_with(".cloudflared-old-") && s.ends_with(".exe"))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn atomic_replace_binary(staged: &Path, target: &Path) -> Result<()> {
    match fs::rename(staged, target) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(first_err) if target.exists() => {
            let backup =
                target.with_file_name(format!(".cloudflared-old-{}.exe", Uuid::new_v4().simple()));
            fs::rename(target, &backup).with_context(|| {
                format!("无法替换现有 cloudflared（可能正在运行，请先停止 Tunnel）: {first_err}")
            })?;
            if let Err(replace_err) = fs::rename(staged, target) {
                let _ = fs::rename(&backup, target);
                return Err(replace_err).context("替换 cloudflared 二进制失败");
            }
            let _ = fs::remove_file(&backup);
            Ok(())
        }
        Err(err) => Err(err).context("替换 cloudflared 二进制失败"),
    }
}

type InstallOutcome = std::result::Result<CloudflaredBinaryStatus, String>;
type InFlightSlot = Option<watch::Receiver<Option<InstallOutcome>>>;

struct InstallerInner {
    state_dir: PathBuf,
    download_url: Option<String>,
    in_flight: Mutex<InFlightSlot>,
}

struct InFlightClearGuard {
    inner: Arc<InstallerInner>,
}

impl Drop for InFlightClearGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.inner.in_flight.lock() {
            *slot = None;
        }
    }
}

impl InstallerInner {
    fn resolve_download_target(&self) -> Result<(Url, AssetKind)> {
        if let Some(custom) = &self.download_url {
            let url = validate_download_url(custom)?;
            let kind = if url.path().ends_with(".tgz") || url.path().ends_with(".tar.gz") {
                AssetKind::TgzArchive
            } else {
                AssetKind::RawBinary
            };
            return Ok((url, kind));
        }
        let asset = release_asset_for(std::env::consts::OS, std::env::consts::ARCH)?;
        let url =
            validate_download_url(&format!("{GITHUB_LATEST_DOWNLOAD_BASE}/{}", asset.filename))?;
        Ok((url, asset.kind))
    }

    async fn probe_staged(&self, path: &Path) -> Result<String> {
        probe_cloudflared_version(path).await
    }

    async fn run_install(&self) -> Result<CloudflaredBinaryStatus> {
        let (url, asset_kind) = self.resolve_download_target()?;
        let target_path = managed_binary_path(&self.state_dir);
        let bin_dir = target_path
            .parent()
            .expect("managed binary path has bin parent")
            .to_path_buf();
        fs::create_dir_all(&bin_dir).context("创建 cloudflared 安装目录失败")?;
        #[cfg(windows)]
        sweep_old_backups(&bin_dir);

        let suffix = if cfg!(windows) { ".tmp.exe" } else { ".tmp" };
        let staged_path = bin_dir.join(format!(".cloudflared-{}{suffix}", Uuid::new_v4().simple()));
        let mut staged_guard = TempFileGuard::new(staged_path);

        match asset_kind {
            AssetKind::RawBinary => {
                let dest = staged_guard.path().to_path_buf();
                tokio::task::spawn_blocking(move || download_url_to_file(&url, &dest))
                    .await
                    .context("cloudflared 下载任务异常退出")??;
            }
            AssetKind::TgzArchive => {
                let archive_path =
                    bin_dir.join(format!(".cloudflared-{}.tgz", Uuid::new_v4().simple()));
                let archive_guard = TempFileGuard::new(archive_path);
                let dest = archive_guard.path().to_path_buf();
                tokio::task::spawn_blocking(move || download_url_to_file(&url, &dest))
                    .await
                    .context("cloudflared 下载任务异常退出")??;
                extract_tgz_cloudflared(archive_guard.path(), &bin_dir, staged_guard.path())
                    .await?;
            }
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(staged_guard.path(), fs::Permissions::from_mode(0o755))
                .context("设置 cloudflared 可执行权限失败")?;
        }

        let version = self
            .probe_staged(staged_guard.path())
            .await
            .context("下载的 cloudflared 未通过 --version 探活")?;

        let staged_for_replace = staged_guard.path().to_path_buf();
        let target_for_replace = target_path.clone();
        tokio::task::spawn_blocking(move || {
            atomic_replace_binary(&staged_for_replace, &target_for_replace)
        })
        .await
        .context("替换 cloudflared 任务异常退出")??;
        staged_guard.disarm();

        let resolved = std::path::absolute(&target_path).unwrap_or(target_path);
        Ok(CloudflaredBinaryStatus {
            installed: true,
            source: Some(CloudflaredBinarySource::Managed),
            path: Some(resolved),
            version: Some(version),
            error: None,
        })
    }
}

#[allow(dead_code)]
#[derive(Clone)]
pub(super) struct CloudflaredInstaller {
    inner: Arc<InstallerInner>,
}

impl fmt::Debug for CloudflaredInstaller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudflaredInstaller")
            .field("state_dir", &self.inner.state_dir)
            .field("has_custom_url", &self.inner.download_url.is_some())
            .field("installing", &self.is_installing())
            .finish()
    }
}

#[allow(dead_code)]
impl CloudflaredInstaller {
    pub(super) fn new(state_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(InstallerInner {
                state_dir,
                download_url: None,
                in_flight: Mutex::new(None),
            }),
        }
    }

    pub(super) fn with_download_url(self, url: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(InstallerInner {
                state_dir: self.inner.state_dir.clone(),
                download_url: Some(url.into()),
                in_flight: Mutex::new(None),
            }),
        }
    }

    pub(super) fn target_path(&self) -> PathBuf {
        managed_binary_path(&self.inner.state_dir)
    }

    pub(super) fn is_installing(&self) -> bool {
        self.inner
            .in_flight
            .lock()
            .expect("cloudflared installer lock poisoned")
            .is_some()
    }

    pub(super) async fn install(&self) -> Result<CloudflaredBinaryStatus> {
        let mut rx = {
            let mut slot = self
                .inner
                .in_flight
                .lock()
                .expect("cloudflared installer lock poisoned");
            if let Some(existing) = slot.as_ref() {
                existing.clone()
            } else {
                let (tx, rx) = watch::channel(None);
                *slot = Some(rx.clone());
                let inner = Arc::clone(&self.inner);
                tokio::spawn(async move {
                    let clear = InFlightClearGuard {
                        inner: Arc::clone(&inner),
                    };
                    let result = inner.run_install().await.map_err(|e| format!("{e:#}"));
                    drop(clear);
                    let _ = tx.send(Some(result));
                });
                rx
            }
        };

        let outcome = rx
            .wait_for(Option::is_some)
            .await
            .map_err(|_| anyhow!("cloudflared 安装任务异常退出"))?
            .clone()
            .expect("watch waiter guarantees Some");
        outcome.map_err(|msg| anyhow!("{msg}"))
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum TunnelStateKind {
    #[default]
    Stopped,
    Starting,
    Connected,
    Reconnecting,
    Error,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TunnelRuntimeSnapshot {
    pub state: TunnelStateKind,
    pub active_connections: usize,
    pub restart_count: u32,
    pub edge_location: Option<String>,
    pub last_error: Option<String>,
    pub connected_at: Option<i64>,
    pub updated_at: i64,
}

impl Default for TunnelRuntimeSnapshot {
    fn default() -> Self {
        Self {
            state: TunnelStateKind::Stopped,
            active_connections: 0,
            restart_count: 0,
            edge_location: None,
            last_error: None,
            connected_at: None,
            updated_at: 0,
        }
    }
}

impl TunnelRuntimeSnapshot {
    fn stopped() -> Self {
        Self {
            state: TunnelStateKind::Stopped,
            active_connections: 0,
            restart_count: 0,
            edge_location: None,
            last_error: None,
            connected_at: None,
            updated_at: now(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct BackoffConfig {
    initial: Duration,
    max: Duration,
    stable_reset: Duration,
}

impl Default for BackoffConfig {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
            stable_reset: Duration::from_secs(30),
        }
    }
}

impl BackoffConfig {
    fn delay_for(self, attempt: u32) -> Duration {
        let shift = attempt.min(16);
        let factor = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial.saturating_mul(factor).min(self.max)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StderrEvent {
    Registered {
        conn_index: Option<u32>,
        location: Option<String>,
    },
    Unregistered {
        conn_index: Option<u32>,
    },
    FatalTokenError,
    ErrorLine(String),
}

fn is_fatal_token_error(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("provided tunnel token is not valid")
        || lower.contains("invalid tunnel token")
        || lower.contains("failed to parse tunnel token")
        || lower.contains("invalid tunnel secret")
        || lower.contains("tunnel not found")
        || (lower.contains("unauthorized")
            && (lower.contains("tunnel")
                || lower.contains("token")
                || lower.contains("secret")
                || lower.contains("credentials")))
}

fn extract_kv_str(line: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    for token in line.split_ascii_whitespace() {
        if let Some(raw) = token.strip_prefix(&prefix) {
            let trimmed = raw.trim_matches('"').trim_end_matches([',', ';']);
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn extract_kv_u32(line: &str, key: &str) -> Option<u32> {
    extract_kv_str(line, key)?.parse::<u32>().ok()
}

fn parse_stderr_event(line: &str) -> Option<StderrEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let message = map
            .get("message")
            .or_else(|| map.get("msg"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let error = map.get("error").and_then(Value::as_str).unwrap_or("");
        let level = map.get("level").and_then(Value::as_str).unwrap_or("");
        let combined = match (message.is_empty(), error.is_empty()) {
            (false, false) => format!("{message}: {error}"),
            (false, true) => message.to_owned(),
            (true, false) => error.to_owned(),
            (true, true) => String::new(),
        };
        if is_fatal_token_error(&combined) {
            return Some(StderrEvent::FatalTokenError);
        }
        let lower_msg = message.to_ascii_lowercase();
        let conn_index = map
            .get("connIndex")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        if lower_msg.contains("unregistered tunnel connection") {
            return Some(StderrEvent::Unregistered { conn_index });
        }
        if lower_msg.contains("registered tunnel connection") {
            let location = map
                .get("location")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            return Some(StderrEvent::Registered {
                conn_index,
                location,
            });
        }
        if (level.eq_ignore_ascii_case("error") || level.eq_ignore_ascii_case("fatal"))
            && !combined.is_empty()
        {
            return Some(StderrEvent::ErrorLine(combined));
        }
        return None;
    }

    if is_fatal_token_error(trimmed) {
        return Some(StderrEvent::FatalTokenError);
    }

    let lower = trimmed.to_ascii_lowercase();
    // Check "unregistered" before "registered" because it contains the latter as a substring.
    if lower.contains("unregistered tunnel connection") {
        return Some(StderrEvent::Unregistered {
            conn_index: extract_kv_u32(trimmed, "connIndex"),
        });
    }
    if lower.contains("registered tunnel connection") {
        return Some(StderrEvent::Registered {
            conn_index: extract_kv_u32(trimmed, "connIndex"),
            location: extract_kv_str(trimmed, "location"),
        });
    }
    if trimmed.contains(" ERR ")
        || trimmed.contains(" FTL ")
        || trimmed.starts_with("ERR ")
        || trimmed.starts_with("FTL ")
        || lower.starts_with("error:")
        || lower.starts_with("fatal:")
    {
        return Some(StderrEvent::ErrorLine(trimmed.to_owned()));
    }
    None
}

fn sanitize_error_summary(raw: &str, token: &str) -> String {
    let redacted = if token.is_empty() {
        raw.trim().to_owned()
    } else {
        raw.trim().replace(token, "[REDACTED]")
    };
    let mut out: String = redacted.chars().take(MAX_ERROR_SUMMARY_CHARS).collect();
    if redacted.chars().count() > MAX_ERROR_SUMMARY_CHARS {
        out.push_str("...");
    }
    out
}

#[derive(Default)]
struct ActiveConnections {
    indexed: BTreeSet<u32>,
    unindexed: usize,
}

impl ActiveConnections {
    fn register(&mut self, conn_index: Option<u32>) {
        match conn_index {
            Some(idx) => {
                self.indexed.insert(idx);
            }
            None => {
                self.unindexed = self.unindexed.saturating_add(1);
            }
        }
    }

    fn unregister(&mut self, conn_index: Option<u32>) {
        match conn_index {
            Some(idx) => {
                self.indexed.remove(&idx);
            }
            None => {
                if self.unindexed > 0 {
                    self.unindexed -= 1;
                } else if let Some(&last) = self.indexed.iter().next_back() {
                    self.indexed.remove(&last);
                }
            }
        }
    }

    fn count(&self) -> usize {
        self.indexed.len().saturating_add(self.unindexed)
    }

    fn clear(&mut self) {
        self.indexed.clear();
        self.unindexed = 0;
    }
}

async fn io_drain(mut reader: impl AsyncRead + Unpin) -> io::Result<()> {
    let mut buf = [0u8; 4096];
    loop {
        if reader.read(&mut buf).await? == 0 {
            return Ok(());
        }
    }
}

async fn read_bounded_line(
    reader: &mut BufReader<impl AsyncRead + Unpin>,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<usize> {
    buf.clear();
    let mut total = 0usize;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(total);
        }
        let newline = chunk.iter().position(|&b| b == b'\n');
        let take_len = newline.map_or(chunk.len(), |idx| idx + 1);
        let room = max_bytes.saturating_sub(buf.len());
        let copy_len = take_len.min(room);
        if copy_len > 0 {
            buf.extend_from_slice(&chunk[..copy_len]);
        }
        reader.consume(take_len);
        total = total.saturating_add(take_len);
        if newline.is_some() {
            return Ok(total);
        }
    }
}

fn build_tunnel_command(binary_path: &Path, token: &str) -> Command {
    let mut cmd = Command::new(binary_path);
    cmd.args([
        "tunnel",
        "--no-autoupdate",
        "--metrics",
        "127.0.0.1:0",
        "run",
    ])
    .env("TUNNEL_TOKEN", token);
    cmd
}

#[derive(Default)]
struct AttemptDiag {
    fatal_error: Option<String>,
    last_stderr_error: Option<String>,
    connected_since: Option<Instant>,
    max_connected_duration: Duration,
}

impl AttemptDiag {
    fn mark_connected(&mut self) {
        self.connected_since.get_or_insert_with(Instant::now);
    }

    fn mark_disconnected(&mut self) {
        if let Some(since) = self.connected_since.take() {
            let elapsed = since.elapsed();
            if elapsed > self.max_connected_duration {
                self.max_connected_duration = elapsed;
            }
        }
    }

    fn longest_connected(&mut self) -> Duration {
        self.mark_disconnected();
        self.max_connected_duration
    }
}

struct RunningTask {
    cancel: Cancellation,
    task: JoinHandle<()>,
}

struct SupervisorInner {
    state_tx: watch::Sender<TunnelRuntimeSnapshot>,
    lifecycle: tokio::sync::Mutex<Option<RunningTask>>,
    backoff: BackoffConfig,
}

impl Drop for SupervisorInner {
    fn drop(&mut self) {
        if let Some(running) = self.lifecycle.get_mut().take() {
            running.cancel.cancel();
            running.task.abort();
        }
    }
}

impl SupervisorInner {
    fn publish(&self, update: impl FnOnce(&mut TunnelRuntimeSnapshot)) {
        self.state_tx.send_modify(|snap| {
            update(snap);
            snap.updated_at = now();
        });
    }
}

#[allow(dead_code)]
#[derive(Clone)]
pub(super) struct CloudflaredSupervisor {
    inner: Arc<SupervisorInner>,
}

impl Default for CloudflaredSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for CloudflaredSupervisor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudflaredSupervisor")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

#[allow(dead_code)]
impl CloudflaredSupervisor {
    pub(super) fn new() -> Self {
        Self::with_backoff(BackoffConfig::default())
    }

    fn with_backoff(backoff: BackoffConfig) -> Self {
        let (state_tx, _) = watch::channel(TunnelRuntimeSnapshot::stopped());
        Self {
            inner: Arc::new(SupervisorInner {
                state_tx,
                lifecycle: tokio::sync::Mutex::new(None),
                backoff,
            }),
        }
    }

    pub(super) fn snapshot(&self) -> TunnelRuntimeSnapshot {
        self.inner.state_tx.borrow().clone()
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<TunnelRuntimeSnapshot> {
        self.inner.state_tx.subscribe()
    }

    pub(super) async fn start(&self, binary_path: impl AsRef<Path>, token: &str) -> Result<()> {
        let binary_path = binary_path.as_ref().to_path_buf();
        ensure!(
            is_executable_file(&binary_path),
            "cloudflared 可执行文件不存在或不可执行"
        );
        let token = validate_tunnel_token(token)?;

        let mut guard = self.inner.lifecycle.lock().await;
        if let Some(existing) = guard.take() {
            existing.cancel.cancel();
            let _ = existing.task.await;
        }

        self.inner.publish(|snap| {
            snap.state = TunnelStateKind::Starting;
            snap.active_connections = 0;
            snap.restart_count = 0;
            snap.edge_location = None;
            snap.last_error = None;
            snap.connected_at = None;
        });

        let cancel = Cancellation::default();
        let inner = Arc::clone(&self.inner);
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            supervise_loop(inner, binary_path, token, task_cancel).await;
        });
        *guard = Some(RunningTask { cancel, task });
        Ok(())
    }

    pub(super) async fn stop(&self) {
        let mut guard = self.inner.lifecycle.lock().await;
        if let Some(existing) = guard.take() {
            existing.cancel.cancel();
            let _ = existing.task.await;
        }
        self.inner.state_tx.send_if_modified(|snap| {
            let changed = snap.state != TunnelStateKind::Stopped
                || snap.active_connections != 0
                || snap.restart_count != 0
                || snap.edge_location.is_some()
                || snap.last_error.is_some()
                || snap.connected_at.is_some();
            if changed {
                snap.state = TunnelStateKind::Stopped;
                snap.active_connections = 0;
                snap.restart_count = 0;
                snap.edge_location = None;
                snap.last_error = None;
                snap.connected_at = None;
                snap.updated_at = now();
            }
            changed
        });
    }
}

async fn supervise_loop(
    inner: Arc<SupervisorInner>,
    binary_path: PathBuf,
    token: String,
    stop_cancel: Cancellation,
) {
    let mut backoff_attempt = 0u32;
    let mut restart_count = 0u32;

    loop {
        if stop_cancel.is_cancelled() {
            break;
        }

        let attempt_cancel = Cancellation::default();
        let stop_bridge = tokio::spawn({
            let stop_cancel = stop_cancel.clone();
            let attempt_cancel = attempt_cancel.clone();
            async move {
                tokio::select! {
                    _ = stop_cancel.cancelled() => attempt_cancel.cancel(),
                    _ = attempt_cancel.cancelled() => {}
                }
            }
        });

        let cmd = build_tunnel_command(&binary_path, &token);
        let spawn_result = ProcessTree::spawn(cmd, Stdio::null(), &attempt_cancel).await;

        let mut diag = AttemptDiag::default();
        let exit_detail = match spawn_result {
            Ok((child, pipes)) => {
                let diag_lock = Mutex::new(AttemptDiag::default());
                let active_lock = Mutex::new(ActiveConnections::default());

                let finish_res = child
                    .finish(&attempt_cancel, async {
                        let out_fut = async {
                            io_drain(pipes.stdout).await?;
                            anyhow::Ok(())
                        };
                        let err_fut = async {
                            let mut reader = BufReader::new(pipes.stderr);
                            let mut line_buf = Vec::new();
                            loop {
                                let n = read_bounded_line(
                                    &mut reader,
                                    &mut line_buf,
                                    MAX_STDERR_LINE_BYTES,
                                )
                                .await?;
                                if n == 0 {
                                    break;
                                }
                                let line = String::from_utf8_lossy(&line_buf);
                                let Some(event) = parse_stderr_event(&line) else {
                                    continue;
                                };
                                match event {
                                    StderrEvent::Registered {
                                        conn_index,
                                        location,
                                    } => {
                                        let count = {
                                            let mut active = active_lock
                                                .lock()
                                                .expect("tunnel connections lock poisoned");
                                            active.register(conn_index);
                                            active.count()
                                        };
                                        {
                                            let mut d = diag_lock
                                                .lock()
                                                .expect("tunnel diag lock poisoned");
                                            d.mark_connected();
                                        }
                                        inner.publish(|snap| {
                                            let becoming_connected =
                                                snap.state != TunnelStateKind::Connected;
                                            snap.state = TunnelStateKind::Connected;
                                            snap.active_connections = count;
                                            if let Some(loc) = location {
                                                snap.edge_location = Some(loc);
                                            }
                                            snap.last_error = None;
                                            if becoming_connected {
                                                snap.connected_at = Some(now());
                                            }
                                        });
                                    }
                                    StderrEvent::Unregistered { conn_index } => {
                                        let count = {
                                            let mut active = active_lock
                                                .lock()
                                                .expect("tunnel connections lock poisoned");
                                            active.unregister(conn_index);
                                            active.count()
                                        };
                                        if count == 0 {
                                            let mut d = diag_lock
                                                .lock()
                                                .expect("tunnel diag lock poisoned");
                                            d.mark_disconnected();
                                        }
                                        inner.publish(|snap| {
                                            snap.active_connections = count;
                                            if count == 0
                                                && snap.state == TunnelStateKind::Connected
                                            {
                                                snap.state = TunnelStateKind::Reconnecting;
                                                snap.edge_location = None;
                                                snap.connected_at = None;
                                            }
                                        });
                                    }
                                    StderrEvent::FatalTokenError => {
                                        {
                                            let mut d = diag_lock
                                                .lock()
                                                .expect("tunnel diag lock poisoned");
                                            d.fatal_error =
                                                Some(FATAL_TOKEN_ERROR_MESSAGE.to_owned());
                                        }
                                        attempt_cancel.cancel();
                                    }
                                    StderrEvent::ErrorLine(raw) => {
                                        let safe = sanitize_error_summary(&raw, &token);
                                        if !safe.is_empty() {
                                            let mut d = diag_lock
                                                .lock()
                                                .expect("tunnel diag lock poisoned");
                                            d.last_stderr_error = Some(safe);
                                        }
                                    }
                                }
                            }
                            anyhow::Ok(())
                        };
                        tokio::try_join!(out_fut, err_fut)?;
                        Ok(())
                    })
                    .await;

                active_lock
                    .into_inner()
                    .expect("tunnel connections lock poisoned")
                    .clear();
                diag = diag_lock.into_inner().expect("tunnel diag lock poisoned");

                match finish_res {
                    Ok((status, ())) => format!(
                        "cloudflared 已退出（退出码 {}）",
                        status.code().unwrap_or(-1)
                    ),
                    Err(err) => sanitize_error_summary(&err.to_string(), &token),
                }
            }
            Err(err) => format!(
                "启动 cloudflared 失败: {}",
                sanitize_error_summary(&err.to_string(), &token)
            ),
        };

        attempt_cancel.cancel();
        let _ = stop_bridge.await;

        if stop_cancel.is_cancelled() {
            break;
        }

        if let Some(fatal) = diag.fatal_error.take() {
            log::warn!("cloudflared 鉴权失败，已停止重试: {fatal}");
            inner.publish(|snap| {
                snap.state = TunnelStateKind::Error;
                snap.active_connections = 0;
                snap.edge_location = None;
                snap.connected_at = None;
                snap.last_error = Some(fatal);
            });
            return;
        }

        if diag.longest_connected() >= inner.backoff.stable_reset {
            backoff_attempt = 0;
        }
        let delay = inner.backoff.delay_for(backoff_attempt);
        backoff_attempt = backoff_attempt.saturating_add(1);
        restart_count = restart_count.saturating_add(1);

        let reason = diag.last_stderr_error.unwrap_or(exit_detail);
        log::warn!(
            "cloudflared 异常退出，将在 {:?} 后第 {} 次重启: {}",
            delay,
            restart_count,
            reason
        );
        inner.publish(|snap| {
            snap.state = TunnelStateKind::Reconnecting;
            snap.active_connections = 0;
            snap.restart_count = restart_count;
            snap.edge_location = None;
            snap.connected_at = None;
            snap.last_error = Some(reason);
        });

        tokio::select! {
            biased;
            _ = stop_cancel.cancelled() => break,
            _ = time::sleep(delay) => {}
        }
    }

    inner.publish(|snap| {
        snap.state = TunnelStateKind::Stopped;
        snap.active_connections = 0;
        snap.edge_location = None;
        snap.connected_at = None;
        snap.last_error = None;
    });
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CloudflaredBinarySource>();
    assert_send_sync::<CloudflaredBinaryStatus>();
    assert_send_sync::<CloudflaredInstaller>();
    assert_send_sync::<TunnelStateKind>();
    assert_send_sync::<TunnelRuntimeSnapshot>();
    assert_send_sync::<CloudflaredSupervisor>();
};

#[cfg(test)]
mod tests {
    use super::*;

    fn make_valid_token(account: &str, tunnel: &str, secret: &str) -> String {
        let payload = serde_json::json!({
            "a": account,
            "t": tunnel,
            "s": secret,
        });
        STANDARD.encode(payload.to_string())
    }

    #[test]
    fn validate_tunnel_token_checks_base64_json_and_never_leaks_secrets() -> Result<()> {
        let token = make_valid_token("acct-123", "tun-456", "sec-789");
        assert_eq!(validate_tunnel_token(&format!("  {token}\n"))?, token);

        let unpadded = STANDARD_NO_PAD.encode(r#"{"a":"acct","t":"tun","s":"sec"}"#);
        assert_eq!(validate_tunnel_token(&unpadded)?, unpadded);

        let secret_marker = "SUPER_SECRET_SHOULD_NEVER_PRINT_999";
        let malformed_cases = [
            "".to_owned(),
            "   ".to_owned(),
            format!("not valid base64 {secret_marker}"),
            format!("{token} extra"),
            STANDARD.encode(format!("not-json-{secret_marker}")),
            STANDARD.encode(format!(r#"["{secret_marker}"]"#)),
            STANDARD.encode(format!(
                r#"{{"a":"{secret_marker}","s":"{secret_marker}"}}"#
            )),
            STANDARD.encode(format!(
                r#"{{"a":"{secret_marker}","t":"{secret_marker}"}}"#
            )),
            STANDARD.encode(format!(
                r#"{{"s":"{secret_marker}","t":"{secret_marker}"}}"#
            )),
            STANDARD.encode(format!(
                r#"{{"a":"{secret_marker}","s":"   ","t":"{secret_marker}"}}"#
            )),
            STANDARD.encode(format!(
                r#"{{"a":123,"s":"{secret_marker}","t":"{secret_marker}"}}"#
            )),
            STANDARD.encode(format!(
                r#"{{"a":"acct","s":"{secret_marker}\n","t":"tun"}}"#
            )),
        ];

        for case in &malformed_cases {
            let err = validate_tunnel_token(case).expect_err("invalid token must fail");
            let msg = format!("{err:#}");
            assert!(
                !msg.contains(secret_marker),
                "error leaked secret marker: {msg}"
            );
            if !case.trim().is_empty() {
                assert!(!msg.contains(case.trim()), "error leaked raw token: {msg}");
            }
        }
        Ok(())
    }
}
