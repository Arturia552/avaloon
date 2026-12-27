mod signature;

use crate::state::field;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, Once},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use url::Url;
use windows_sys::Win32::{
    Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW},
};
use workbench_protocol::{
    update::{
        MAX_RELEASE_REDIRECTS, ReleasePlatform, WINDOWS_INSTALLER_NAME,
        WINDOWS_UPDATE_MANIFEST_URL, parse_stable_version, validate_release_redirect_url,
        validate_windows_installer_url, validate_windows_tag,
    },
    version::compare_versions,
};

const DEFAULT_UPDATE_PUBLIC_KEY: &str =
    "7277418a60cfd7bd237c66845d6b6f406ce0baf9283ff2b8ec0da6d81c20a84a";
const PREFIX: &str = "Avalonz-update-";
const SUFFIX_LEN: usize = 6;
const INSTALLER: &str = WINDOWS_INSTALLER_NAME;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);
const INSTALLER_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_INSTALLER_BYTES: u64 = 512 * 1024 * 1024;

const ENV_PARENT_PID: &str = "AVALONZ_UPDATE_PARENT_PID";
const ENV_INSTALLER_PATH: &str = "AVALONZ_UPDATE_INSTALLER_PATH";
const ENV_TARGET_EXE: &str = "AVALONZ_UPDATE_TARGET_EXE";
const ENV_TEMP_DIR: &str = "AVALONZ_UPDATE_TEMP_DIR";

const INSTALL_HELPER_SCRIPT: &str = concat!(
    "$ErrorActionPreference = 'Stop'; ",
    "$parentPid = 0; ",
    "if ([int]::TryParse($env:AVALONZ_UPDATE_PARENT_PID, [ref]$parentPid) -and $parentPid -gt 0) { ",
    "try { Wait-Process -Id $parentPid -Timeout 15 -ErrorAction SilentlyContinue } catch {} ",
    "}; ",
    "$installer = $env:AVALONZ_UPDATE_INSTALLER_PATH; ",
    "$target = $env:AVALONZ_UPDATE_TARGET_EXE; ",
    "$tempDir = $env:AVALONZ_UPDATE_TEMP_DIR; ",
    "Remove-Item Env:AVALONZ_UPDATE_PARENT_PID,Env:AVALONZ_UPDATE_INSTALLER_PATH,Env:AVALONZ_UPDATE_TARGET_EXE,Env:AVALONZ_UPDATE_TEMP_DIR -ErrorAction SilentlyContinue; ",
    "$exitCode = -1; ",
    "try { ",
    "if (-not [string]::IsNullOrWhiteSpace($installer) -and (Test-Path -LiteralPath $installer -PathType Leaf)) { ",
    "$proc = Start-Process -FilePath $installer -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-', '/CLOSEAPPLICATIONS', '/FORCECLOSEAPPLICATIONS') -Wait -PassThru; ",
    "if ($null -ne $proc) { $exitCode = $proc.ExitCode } ",
    "} ",
    "} catch { ",
    "$exitCode = -1 ",
    "} finally { ",
    "if ($exitCode -eq 0 -and -not [string]::IsNullOrWhiteSpace($target) -and (Test-Path -LiteralPath $target -PathType Leaf)) { ",
    "try { ",
    "$workDir = [System.IO.Path]::GetDirectoryName($target); ",
    "if (-not [string]::IsNullOrWhiteSpace($workDir) -and (Test-Path -LiteralPath $workDir -PathType Container)) { ",
    "Start-Process -FilePath $target -WorkingDirectory $workDir ",
    "} else { ",
    "Start-Process -FilePath $target ",
    "} ",
    "} catch {} ",
    "}; ",
    "if (-not [string]::IsNullOrWhiteSpace($tempDir) -and (Test-Path -LiteralPath $tempDir -PathType Container)) { ",
    "try { Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue } catch {} ",
    "} ",
    "}"
);

fn update_public_key() -> Option<&'static str> {
    option_env!("WINDOWS_UPDATE_PUBLIC_KEY")
        .filter(|key| !key.is_empty())
        .or(Some(DEFAULT_UPDATE_PUBLIC_KEY))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Release {
    platform: String,
    version: String,
    tag: String,
    notes: String,
    url: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    signature: String,
}

struct PreparedRelease {
    version: String,
    sha256: String,
    installer: PathBuf,
    // Drop open handles before `dir` so Windows allows removing the installer and temp directory.
    verified: File,
    active: File,
    dir: TempDir,
}

impl PreparedRelease {
    fn matches(&self, version: &str, sha256: &str) -> bool {
        self.version == version && self.sha256 == sha256
    }

    fn is_usable(&self) -> bool {
        self.verified
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
            && self.active.metadata().is_ok_and(|m| m.is_dir())
            && self.installer.is_file()
    }
}

struct PreparedStore {
    download_lock: Mutex<()>,
    cached: Mutex<Option<PreparedRelease>>,
}

static PREPARED: PreparedStore = PreparedStore::new();

impl PreparedStore {
    const fn new() -> Self {
        Self {
            download_lock: Mutex::new(()),
            cached: Mutex::new(None),
        }
    }

    fn has_usable(&self, version: &str, sha256: &str) -> bool {
        let guard = self.cached.lock().expect("prepared update lock poisoned");
        guard
            .as_ref()
            .is_some_and(|prepared| prepared.matches(version, sha256) && prepared.is_usable())
    }

    fn take_usable(&self, version: &str, sha256: &str) -> Option<PreparedRelease> {
        let mut guard = self.cached.lock().expect("prepared update lock poisoned");
        if guard
            .as_ref()
            .is_some_and(|prepared| prepared.matches(version, sha256) && prepared.is_usable())
        {
            guard.take()
        } else {
            None
        }
    }

    fn restore_if_empty(&self, prepared: PreparedRelease) {
        let discard = {
            let mut guard = self.cached.lock().expect("prepared update lock poisoned");
            if guard.is_none() {
                *guard = Some(prepared);
                None
            } else {
                Some(prepared)
            }
        };
        drop(discard);
    }

    fn clear(&self) {
        let previous = {
            let mut guard = self.cached.lock().expect("prepared update lock poisoned");
            guard.take()
        };
        drop(previous);
    }

    fn prepare_with<R: Read>(
        &self,
        release: &Release,
        url: &Url,
        temp_root: &Path,
        fetch: impl FnOnce(&Url) -> Result<(Option<u64>, R)>,
    ) -> Result<()> {
        if self.has_usable(&release.version, &release.sha256) {
            return Ok(());
        }
        let _download_guard = self
            .download_lock
            .lock()
            .expect("update download lock poisoned");
        if self.has_usable(&release.version, &release.sha256) {
            return Ok(());
        }
        let prepared = download_and_verify(release, url, temp_root, fetch)?;
        let previous = {
            let mut guard = self.cached.lock().expect("prepared update lock poisoned");
            guard.replace(prepared)
        };
        drop(previous);
        Ok(())
    }

    fn take_or_download_with<R: Read>(
        &self,
        release: &Release,
        url: &Url,
        temp_root: &Path,
        fetch: impl FnOnce(&Url) -> Result<(Option<u64>, R)>,
    ) -> Result<PreparedRelease> {
        if let Some(prepared) = self.take_usable(&release.version, &release.sha256) {
            return Ok(prepared);
        }
        let _download_guard = self
            .download_lock
            .lock()
            .expect("update download lock poisoned");
        if let Some(prepared) = self.take_usable(&release.version, &release.sha256) {
            return Ok(prepared);
        }
        download_and_verify(release, url, temp_root, fetch)
    }

    #[cfg(test)]
    fn cached_paths(&self) -> Option<(String, String, PathBuf, PathBuf)> {
        let guard = self.cached.lock().expect("prepared update lock poisoned");
        guard.as_ref().map(|prepared| {
            (
                prepared.version.clone(),
                prepared.sha256.clone(),
                prepared.dir.path().to_path_buf(),
                prepared.installer.clone(),
            )
        })
    }
}

fn validate_release(release: &Release) -> Result<Url> {
    ensure!(
        release.platform == ReleasePlatform::Windows.as_str(),
        "更新清单平台不匹配"
    );
    ensure!(
        parse_stable_version(&release.version).is_some(),
        "更新版本号无效"
    );
    validate_windows_tag(&release.tag, &release.version)?;
    ensure!(!release.notes.trim().is_empty(), "缺少更新说明");
    validate_windows_installer_url(&release.url, &release.version, &release.tag)
}

fn parse_and_verify_release(body: &Value, public_key: Option<&str>) -> Result<(Release, Url)> {
    let release: Release = serde_json::from_value(body.clone())?;
    let url = validate_release(&release)?;
    signature::verify_release(&release, public_key)?;
    Ok((release, url))
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn resolve_redirect_url(current: &Url, location: &str) -> Result<Url> {
    let trimmed = location.trim();
    ensure!(
        !trimmed.is_empty()
            && !trimmed.contains('\\')
            && !trimmed
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
        "重定向地址无效"
    );
    let next = current.join(trimmed).context("重定向地址无效")?;
    validate_release_redirect_url(&next)?;
    Ok(next)
}

fn map_ureq_result(
    result: std::result::Result<ureq::Response, ureq::Error>,
) -> Result<Option<ureq::Response>> {
    match result {
        Ok(response) => Ok(Some(response)),
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(status, _)) => bail!("更新服务返回 HTTP {status}"),
        Err(err) => Err(err.into()),
    }
}

fn fetch_with_redirects(
    initial: &Url,
    mut send: impl FnMut(&Url) -> Result<Option<ureq::Response>>,
) -> Result<Option<ureq::Response>> {
    validate_release_redirect_url(initial)?;
    let mut current = initial.clone();
    let mut visited = HashSet::from([current.as_str().to_owned()]);
    let mut redirects = 0usize;

    loop {
        let Some(response) = send(&current)? else {
            return Ok(None);
        };
        let status = response.status();
        if status == 200 {
            return Ok(Some(response));
        }
        if status == 404 {
            return Ok(None);
        }
        if is_redirect_status(status) {
            ensure!(redirects < MAX_RELEASE_REDIRECTS, "重定向次数超出限制");
            let locations = response.all("Location");
            ensure!(!locations.is_empty(), "重定向响应缺少 Location 头");
            ensure!(locations.len() == 1, "重定向响应包含多个 Location 头");
            let next = resolve_redirect_url(&current, locations[0])?;
            ensure!(visited.insert(next.as_str().to_owned()), "检测到重定向循环");
            current = next;
            redirects += 1;
            continue;
        }
        bail!("更新服务返回 HTTP {status}");
    }
}

fn make_http_sender(timeout: Duration) -> impl FnMut(&Url) -> Result<Option<ureq::Response>> {
    let deadline = Instant::now() + timeout;
    let agent = ureq::AgentBuilder::new()
        .https_only(true)
        .redirects(0)
        .timeout_connect(CONNECT_TIMEOUT.min(timeout))
        .timeout(timeout)
        .build();
    move |url: &Url| {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .context("更新请求超时")?;
        map_ureq_result(
            agent
                .get(url.as_str())
                .set("Accept-Encoding", "identity")
                .timeout(remaining)
                .call(),
        )
    }
}

fn parse_content_length(
    response: &ureq::Response,
    max_bytes: u64,
    invalid_msg: &'static str,
    too_large_msg: &'static str,
) -> Result<Option<u64>> {
    let mut expected = None;
    for raw in response.all("Content-Length") {
        let len: u64 = raw.trim().parse().context(invalid_msg)?;
        ensure!(len <= max_bytes, "{too_large_msg}");
        if let Some(prev) = expected {
            ensure!(prev == len, "{invalid_msg}");
        } else {
            expected = Some(len);
        }
    }
    Ok(expected)
}

fn parse_manifest_response(response: ureq::Response) -> Result<Release> {
    parse_content_length(
        &response,
        MAX_MANIFEST_BYTES as u64,
        "更新清单响应长度无效",
        "更新清单体积超出上限",
    )?;
    let mut body = Vec::new();
    response
        .into_reader()
        .take((MAX_MANIFEST_BYTES as u64) + 1)
        .read_to_end(&mut body)
        .context("读取更新清单失败")?;
    ensure!(body.len() <= MAX_MANIFEST_BYTES, "更新清单体积超出上限");
    serde_json::from_slice(&body).context("无法解析更新清单")
}

fn fetch_manifest_with(
    send: impl FnMut(&Url) -> Result<Option<ureq::Response>>,
) -> Result<Option<Release>> {
    let url = Url::parse(WINDOWS_UPDATE_MANIFEST_URL).expect("static manifest url");
    let Some(response) = fetch_with_redirects(&url, send)? else {
        return Ok(None);
    };
    Ok(Some(parse_manifest_response(response)?))
}

fn offer(release: &Release, current: &str, dismissed: Option<&str>) -> Result<Value> {
    validate_release(release)?;
    let ordering = compare_versions(&release.version, current).context("无法读取客户端版本")?;
    if !ordering.is_gt() {
        return Ok(Value::Null);
    }
    let dismissed = dismissed
        .and_then(|previous| compare_versions(&release.version, previous))
        .is_some_and(|ord| !ord.is_gt());
    let mut value = json!(release);
    value["dismissed"] = json!(dismissed);
    Ok(value)
}

fn check_with(
    body: &Value,
    public_key: Option<&str>,
    send: impl FnMut(&Url) -> Result<Option<ureq::Response>>,
) -> Result<Value> {
    let current = field(body, "current")?;
    ensure!(
        compare_versions(current, current).is_some(),
        "无法读取客户端版本"
    );
    let Some(release) = fetch_manifest_with(send)? else {
        return Ok(Value::Null);
    };
    validate_release(&release)?;
    signature::verify_release(&release, public_key)?;
    offer(&release, current, body["dismissed"].as_str())
}

pub(super) fn check(body: &Value) -> Result<Value> {
    static SWEEP: Once = Once::new();
    SWEEP.call_once(|| clean_finished(&std::env::temp_dir()));
    check_with(
        body,
        update_public_key(),
        make_http_sender(MANIFEST_TIMEOUT),
    )
}

fn hold_directory(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn clean_finished(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(suffix) = name.to_str().and_then(|s| s.strip_prefix(PREFIX)) else {
            continue;
        };
        if suffix.len() != SUFFIX_LEN || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let path = entry.path();
        // A live downloader denies directory deletion, including between file handles.
        let Ok(dir) = File::options()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
        else {
            continue;
        };
        if !dir
            .metadata()
            .is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        {
            continue;
        }
        // Windows refuses writable/delete-on-close access while the EXE is mapped,
        // including when the installer has outlived the client that launched it.
        match File::options()
            .write(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path.join(INSTALLER))
        {
            Ok(file) => drop(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        drop(dir);
        let _ = fs::remove_dir(path);
    }
}

fn parse_installer_response(
    response: ureq::Response,
) -> Result<(Option<u64>, Box<dyn Read + Send + Sync>)> {
    for raw in response.all("Content-Encoding") {
        let encoding = raw.trim();
        ensure!(
            encoding.is_empty() || encoding.eq_ignore_ascii_case("identity"),
            "安装包响应编码不受支持"
        );
    }
    let expected_size = parse_content_length(
        &response,
        MAX_INSTALLER_BYTES,
        "安装包响应长度无效",
        "安装包体积超出上限",
    )?;
    if let Some(size) = expected_size {
        ensure!(size > 0, "安装包下载不完整");
    }
    Ok((expected_size, response.into_reader()))
}

fn fetch_installer_with(
    url: &Url,
    send: impl FnMut(&Url) -> Result<Option<ureq::Response>>,
) -> Result<(Option<u64>, Box<dyn Read + Send + Sync>)> {
    let response = fetch_with_redirects(url, send)?.context("更新服务返回 HTTP 404")?;
    parse_installer_response(response)
}

fn fetch_installer(url: &Url) -> Result<(Option<u64>, Box<dyn Read + Send + Sync>)> {
    fetch_installer_with(url, make_http_sender(INSTALLER_TIMEOUT))
}

fn download_and_verify_with_limit<R: Read>(
    release: &Release,
    url: &Url,
    temp_root: &Path,
    max_bytes: u64,
    fetch: impl FnOnce(&Url) -> Result<(Option<u64>, R)>,
) -> Result<PreparedRelease> {
    let (expected_size, reader) = fetch(url)?;
    let limit = match expected_size {
        Some(size) => {
            ensure!(size > 0, "安装包下载不完整");
            ensure!(size <= max_bytes, "安装包体积超出上限");
            size
        }
        None => max_bytes,
    };
    let dir = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(SUFFIX_LEN)
        .tempdir_in(temp_root)?;
    let active = hold_directory(dir.path())?;
    let installer = dir.path().join(INSTALLER);
    {
        let mut file = File::create_new(&installer)?;
        let mut limited = reader.take(limit.saturating_add(1));
        let written = io::copy(&mut limited, &mut file)?;
        ensure!(written > 0, "安装包下载不完整");
        ensure!(written <= max_bytes, "安装包体积超出上限");
        if let Some(size) = expected_size {
            ensure!(written == size, "安装包下载不完整");
        }
    }
    let verified = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&installer)?;
    signature::verify_file(&verified, &release.sha256)?;
    Ok(PreparedRelease {
        version: release.version.clone(),
        sha256: release.sha256.clone(),
        installer,
        verified,
        active,
        dir,
    })
}

fn download_and_verify<R: Read>(
    release: &Release,
    url: &Url,
    temp_root: &Path,
    fetch: impl FnOnce(&Url) -> Result<(Option<u64>, R)>,
) -> Result<PreparedRelease> {
    download_and_verify_with_limit(release, url, temp_root, MAX_INSTALLER_BYTES, fetch)
}

fn powershell_executable_from(system_root: &Path) -> PathBuf {
    system_root
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

fn powershell_executable() -> Result<PathBuf> {
    let system_root = std::env::var_os("SystemRoot")
        .filter(|value| !value.is_empty())
        .context("无法读取 SystemRoot 环境变量")?;
    Ok(powershell_executable_from(Path::new(&system_root)))
}

struct InstallLaunch<'a> {
    powershell: &'a Path,
    parent_pid: u32,
    installer: &'a Path,
    target_exe: &'a Path,
    temp_dir: &'a Path,
    working_dir: &'a Path,
}

fn build_install_helper_command(launch: &InstallLaunch<'_>) -> Command {
    let mut cmd = Command::new(launch.powershell);
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-Command",
        INSTALL_HELPER_SCRIPT,
    ])
    .current_dir(launch.working_dir)
    .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .env(ENV_PARENT_PID, launch.parent_pid.to_string())
    .env(ENV_INSTALLER_PATH, launch.installer)
    .env(ENV_TARGET_EXE, launch.target_exe)
    .env(ENV_TEMP_DIR, launch.temp_dir);
    cmd
}

struct InstallContext<'a> {
    public_key: Option<&'a str>,
    temp_root: &'a Path,
    powershell: &'a Path,
    target_exe: &'a Path,
    parent_pid: u32,
}

fn prepare_with<R: Read>(
    store: &PreparedStore,
    body: &Value,
    public_key: Option<&str>,
    temp_root: &Path,
    fetch: impl FnOnce(&Url) -> Result<(Option<u64>, R)>,
) -> Result<()> {
    let (release, url) = parse_and_verify_release(body, public_key)?;
    store.prepare_with(&release, &url, temp_root, fetch)
}

fn install_with<R: Read>(
    store: &PreparedStore,
    body: &Value,
    ctx: &InstallContext<'_>,
    fetch: impl FnOnce(&Url) -> Result<(Option<u64>, R)>,
    spawn_helper: impl FnOnce(Command) -> Result<()>,
) -> Result<()> {
    let (release, url) = parse_and_verify_release(body, ctx.public_key)?;
    let prepared = store.take_or_download_with(&release, &url, ctx.temp_root, fetch)?;
    let cmd = build_install_helper_command(&InstallLaunch {
        powershell: ctx.powershell,
        parent_pid: ctx.parent_pid,
        installer: &prepared.installer,
        target_exe: ctx.target_exe,
        temp_dir: prepared.dir.path(),
        working_dir: ctx.temp_root,
    });
    match spawn_helper(cmd) {
        Ok(()) => {
            let PreparedRelease {
                verified,
                active,
                dir,
                ..
            } = prepared;
            let _kept_dir = dir.keep();
            drop(verified);
            drop(active);
            store.clear();
            Ok(())
        }
        Err(err) => {
            store.restore_if_empty(prepared);
            Err(err)
        }
    }
}

pub(super) fn prepare(body: &Value) -> Result<()> {
    prepare_with(
        &PREPARED,
        body,
        update_public_key(),
        &std::env::temp_dir(),
        fetch_installer,
    )
}

pub(super) fn install(body: &Value) -> Result<()> {
    let temp_root = std::env::temp_dir();
    let powershell = powershell_executable()?;
    let target_exe = std::env::current_exe().context("无法获取当前程序路径")?;
    let ctx = InstallContext {
        public_key: update_public_key(),
        temp_root: &temp_root,
        powershell: &powershell,
        target_exe: &target_exe,
        parent_pid: std::process::id(),
    };
    install_with(&PREPARED, body, &ctx, fetch_installer, |mut cmd| {
        cmd.spawn().context("无法启动安装辅助进程")?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use sha2::{Digest, Sha256};
    use std::{
        collections::HashMap,
        ffi::OsStr,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use workbench_protocol::{SigningKey, sign_record_digest};

    fn test_signing_key() -> (SigningKey, String) {
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let public_key = hex::encode(signing_key.verifying_key().to_bytes());
        (signing_key, public_key)
    }

    fn github_installer_url(version: &str) -> String {
        format!(
            "https://github.com/Arturia552/avaloon/releases/download/windows-v{version}/{INSTALLER}"
        )
    }

    fn signed_release(signing_key: &SigningKey, version: &str, payload: &[u8]) -> Value {
        let sha256 = hex::encode(Sha256::digest(payload));
        let notes = format!("更新内容 {version}");
        let signature = sign_record_digest(
            signing_key,
            "windows-update/v1",
            &[version, &sha256, &notes],
        );
        json!({
            "platform": "windows",
            "version": version,
            "tag": format!("windows-v{version}"),
            "notes": notes,
            "url": github_installer_url(version),
            "sha256": sha256,
            "signature": signature,
            "dismissed": false,
        })
    }

    #[test]
    fn prepare_caches_verified_installer_idempotently_and_locks_file() -> Result<()> {
        let (signing_key, public_key) = test_signing_key();
        let root = tempfile::tempdir()?;
        let store = PreparedStore::new();
        let payload = b"Avalonz installer v1.0.0";
        let release_v1 = signed_release(&signing_key, "1.0.0", payload);
        let downloads = AtomicUsize::new(0);

        prepare_with(&store, &release_v1, Some(&public_key), root.path(), |_| {
            downloads.fetch_add(1, Ordering::SeqCst);
            Ok((
                Some(payload.len() as u64),
                io::Cursor::new(payload.to_vec()),
            ))
        })?;
        assert_eq!(downloads.load(Ordering::SeqCst), 1);

        let (version, sha256, dir, installer) = store
            .cached_paths()
            .context("prepared release should be cached")?;
        assert_eq!(version, "1.0.0");
        assert_eq!(sha256, release_v1["sha256"].as_str().unwrap());
        assert!(dir.is_dir());
        assert_eq!(fs::read(&installer)?, payload);

        // Held FILE_SHARE_READ and hold_directory handles block tampering and startup sweep.
        assert!(File::options().write(true).open(&installer).is_err());
        assert!(fs::remove_file(&installer).is_err());
        clean_finished(root.path());
        assert!(installer.is_file());

        // Same (version, sha256) hits cache without downloading again.
        prepare_with(&store, &release_v1, Some(&public_key), root.path(), |_| {
            downloads.fetch_add(1, Ordering::SeqCst);
            Err::<(Option<u64>, io::Empty), _>(anyhow!("cache hit must not download"))
        })?;
        assert_eq!(downloads.load(Ordering::SeqCst), 1);
        let (_, _, dir_after, _) = store
            .cached_paths()
            .context("prepared release should remain cached")?;
        assert_eq!(dir_after, dir);

        // Invalid signature, platform, tag, URL, version, or notes fail before touching cache.
        let mut bad_sig = release_v1.clone();
        bad_sig["signature"] = json!("00".repeat(64));
        assert!(
            prepare_with(&store, &bad_sig, Some(&public_key), root.path(), |_| {
                Ok((
                    Some(payload.len() as u64),
                    io::Cursor::new(payload.to_vec()),
                ))
            })
            .is_err()
        );
        let mut bad_platform = release_v1.clone();
        bad_platform["platform"] = json!("android");
        assert!(
            prepare_with(
                &store,
                &bad_platform,
                Some(&public_key),
                root.path(),
                |_| {
                    Ok((
                        Some(payload.len() as u64),
                        io::Cursor::new(payload.to_vec()),
                    ))
                }
            )
            .is_err()
        );
        let mut bad_tag = release_v1.clone();
        bad_tag["tag"] = json!("windows-v2.0.0");
        assert!(
            prepare_with(&store, &bad_tag, Some(&public_key), root.path(), |_| {
                Ok((
                    Some(payload.len() as u64),
                    io::Cursor::new(payload.to_vec()),
                ))
            })
            .is_err()
        );
        let mut bad_url = release_v1.clone();
        bad_url["url"] = json!(
            "https://evil.example/Arturia552/avaloon/releases/download/windows-v1.0.0/Avalonz-setup.exe"
        );
        assert!(
            prepare_with(&store, &bad_url, Some(&public_key), root.path(), |_| {
                Ok((
                    Some(payload.len() as u64),
                    io::Cursor::new(payload.to_vec()),
                ))
            })
            .is_err()
        );
        let mut bad_semver = release_v1.clone();
        bad_semver["version"] = json!("1.0.0-rc.1");
        bad_semver["tag"] = json!("windows-v1.0.0-rc.1");
        assert!(
            prepare_with(&store, &bad_semver, Some(&public_key), root.path(), |_| {
                Ok((
                    Some(payload.len() as u64),
                    io::Cursor::new(payload.to_vec()),
                ))
            })
            .is_err()
        );
        let mut empty_notes = release_v1.clone();
        empty_notes["notes"] = json!("   ");
        assert!(
            prepare_with(&store, &empty_notes, Some(&public_key), root.path(), |_| {
                Ok((
                    Some(payload.len() as u64),
                    io::Cursor::new(payload.to_vec()),
                ))
            })
            .is_err()
        );
        assert_eq!(store.cached_paths().map(|(_, _, path, _)| path), Some(dir));

        // Oversized download stream and SHA-256 mismatch are rejected.
        let (parsed_release, parsed_url) =
            parse_and_verify_release(&release_v1, Some(&public_key))?;
        assert!(
            download_and_verify_with_limit(&parsed_release, &parsed_url, root.path(), 8, |_| Ok((
                None,
                io::Cursor::new(payload.to_vec())
            )),)
            .is_err()
        );
        assert!(
            download_and_verify_with_limit(
                &parsed_release,
                &parsed_url,
                root.path(),
                MAX_INSTALLER_BYTES,
                |_| Ok((
                    Some(payload.len() as u64),
                    io::Cursor::new(b"tampered installer bytes".to_vec()),
                )),
            )
            .is_err()
        );

        // install_with refuses tampered metadata before spawning helper, restores cache on
        // spawn failure, and consumes cached installer on successful launch.
        let powershell = powershell_executable_from(Path::new(r"C:\Windows"));
        let target_exe = Path::new(r"C:\Program Files\Avalonz\Avalonz.exe");
        let ctx = InstallContext {
            public_key: Some(&public_key),
            temp_root: root.path(),
            powershell: &powershell,
            target_exe,
            parent_pid: 42424,
        };
        assert!(
            install_with(
                &store,
                &bad_url,
                &ctx,
                |_| Err::<(Option<u64>, io::Empty), _>(anyhow!("must not fetch invalid url")),
                |_| Err(anyhow!("must not spawn helper for invalid url")),
            )
            .is_err()
        );
        assert!(
            install_with(
                &store,
                &release_v1,
                &ctx,
                |_| Err::<(Option<u64>, io::Empty), _>(anyhow!(
                    "cached release must not redownload"
                )),
                |_| Err(anyhow!("simulated helper spawn failure")),
            )
            .is_err()
        );
        assert!(store.cached_paths().is_some());

        let mut launched_installer = None;
        install_with(
            &store,
            &release_v1,
            &ctx,
            |_| Err::<(Option<u64>, io::Empty), _>(anyhow!("cached release must not redownload")),
            |cmd| {
                let envs: HashMap<&OsStr, Option<&OsStr>> = cmd.get_envs().collect();
                launched_installer = envs
                    .get(OsStr::new(ENV_INSTALLER_PATH))
                    .and_then(|v| *v)
                    .map(PathBuf::from);
                Ok(())
            },
        )?;
        assert_eq!(launched_installer.as_deref(), Some(installer.as_path()));
        assert!(store.cached_paths().is_none());
        Ok(())
    }
}
