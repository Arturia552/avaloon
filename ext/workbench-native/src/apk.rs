use crate::{
    process::{self, Cancellation, ProcessTree},
    remote_storage::Device,
    state::{State, id},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};

struct Artifact {
    file: File,
    _dir: TempDir,
    size: u64,
    hash: String,
}

fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> std::io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, buf, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "failed to fill whole buffer",
            ));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

enum Job {
    Building(&'static str),
    Ready(Arc<Artifact>),
    Failed(String),
}

struct ActiveBuild {
    id: String,
    cancel: Cancellation,
}

#[derive(Default)]
pub(crate) struct Builds {
    active: Option<ActiveBuild>,
    requests: HashMap<(String, String), String>,
    jobs: HashMap<String, Job>,
}

impl Builds {
    pub(crate) fn forget(&mut self, device: &str) {
        self.requests.retain(|(id, _), _| id != device);
        if self
            .active
            .as_ref()
            .is_some_and(|active| !self.requests.values().any(|v| v == &active.id))
            && let Some(active) = self.active.take()
        {
            active.cancel.cancel();
        }
        self.prune();
    }

    fn prune(&mut self) {
        self.jobs.retain(|id, _| {
            self.active.as_ref().is_some_and(|active| active.id == *id)
                || self.requests.values().any(|v| v == id)
        });
    }
}

impl Drop for Builds {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
        }
    }
}

fn workspace() -> Result<PathBuf> {
    let starts = [
        std::env::current_dir().ok(),
        std::env::current_exe().ok(),
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR"))),
    ];
    for start in starts.into_iter().flatten() {
        for root in start.ancestors() {
            if root.join("ext/workbench-native/Cargo.toml").is_file()
                && fs::read(root.join("mobile/nsh.json"))
                    .ok()
                    .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
                    .is_some_and(|v| v["id"] == "dev.workbench.mobile")
            {
                return Ok(root.into());
            }
        }
    }
    bail!("找不到 Avalonz 源码，请从 Avalonz 工作区启动桌面端")
}

fn run_package(
    cmd: Command,
    cancel: &Cancellation,
    progress: impl Fn(&'static str),
) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "APK 构建已取消");
    process::runtime()?.block_on(async {
        let (child, pipes) = ProcessTree::spawn(cmd, Stdio::null(), cancel)
            .await
            .map_err(|err| {
                if cancel.is_cancelled() {
                    anyhow::anyhow!("APK 构建已取消")
                } else {
                    err.context("无法运行 nsh 打包工具")
                }
            })?;
        let mut stdout = pipes.stdout;
        let mut log = BufReader::new(pipes.stderr);
        let mut tail = VecDeque::with_capacity(4);
        let drain_stdout = async {
            let mut sink = tokio::io::sink();
            tokio::io::copy(&mut stdout, &mut sink).await?;
            Ok::<_, anyhow::Error>(())
        };
        let read_stderr = async {
            let mut line = Vec::new();
            loop {
                line.clear();
                let n = log.read_until(b'\n', &mut line).await?;
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&line);
                if text.contains("built libnsh.so") {
                    progress("正在打包并签名");
                } else if text.contains("bytecode") {
                    progress("正在编译 arm64-v8a 原生库");
                }
                if tail.len() == 4 {
                    tail.pop_front();
                }
                tail.push_back(text.trim().chars().take(500).collect::<String>());
            }
            Ok::<_, anyhow::Error>(())
        };
        let (status, _) = child
            .finish(cancel, async { tokio::try_join!(drain_stdout, read_stderr) })
            .await
            .map_err(|err| {
                if cancel.is_cancelled() {
                    anyhow::anyhow!("APK 构建已取消")
                } else {
                    err
                }
            })?;
        ensure!(
            status.success(),
            "APK 构建失败 ({status}): {}",
            tail.make_contiguous().join("\n")
        );
        Ok(())
    })
}

fn build(cancel: &Cancellation, progress: impl Fn(&'static str)) -> Result<Artifact> {
    ensure!(!cancel.is_cancelled(), "APK 构建已取消");
    let root = workspace()?;
    let local = root
        .join(".local/toolchain/nsh/bin")
        .join(format!("nsh{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = Command::new(if local.is_file() {
        local
    } else {
        PathBuf::from("nsh")
    });
    let dir = tempfile::tempdir()?;
    cmd.current_dir(root)
        .args([
            "package",
            "--target",
            "android",
            "--abi",
            "arm64-v8a",
            "--out",
        ])
        .arg(dir.path())
        .arg("mobile");
    run_package(cmd, cancel, &progress)?;
    ensure!(!cancel.is_cancelled(), "APK 构建已取消");
    progress("正在校验构建产物");
    let path = dir.path().join("Avalonz.apk");
    let mut file = File::open(&path).context("构建未生成 Avalonz.apk")?;
    let size = file.metadata()?.len();
    ensure!(size > 0 && size <= u64::from(u32::MAX), "APK 大小无效");
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        ensure!(!cancel.is_cancelled(), "APK 构建已取消");
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(Artifact {
        file,
        _dir: dir,
        size,
        hash: hex::encode(digest.finalize()),
    })
}

const TEXT_CHUNK_BYTES: u64 = 180 * 1024;
const BINARY_CHUNK_BYTES: u64 = 480 * 1024;

fn read_chunk(
    st: &Arc<State>,
    device: &Device<'_>,
    body: &Value,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let key = (device.id.to_owned(), device.public_key.to_owned());
    let builds = st.apk.lock().expect("APK build lock");
    let Some(id) = builds.requests.get(&key) else {
        bail!("此设备没有待接收的 APK");
    };
    ensure!(body["id"] == *id, "此设备请求的构建已改变");
    let Job::Ready(apk) = &builds.jobs[id] else {
        bail!("APK 尚未就绪")
    };
    let offset = body["offset"].as_u64().context("缺少文件偏移")?;
    ensure!(offset < apk.size, "文件偏移超出范围");
    let apk = apk.clone();
    drop(builds);
    let mut bytes = vec![0; (apk.size - offset).min(max_bytes) as usize];
    read_exact_at(&apk.file, offset, &mut bytes)?;
    Ok(bytes)
}

pub(crate) fn chunk_bytes(st: &Arc<State>, device: &Device<'_>, body: &Value) -> Result<Vec<u8>> {
    read_chunk(st, device, body, BINARY_CHUNK_BYTES)
}

pub(crate) fn request(
    st: &Arc<State>,
    device: &Device<'_>,
    route: &str,
    body: &Value,
) -> Result<Value> {
    if route == "/apk/chunk" {
        let bytes = read_chunk(st, device, body, TEXT_CHUNK_BYTES)?;
        return Ok(json!(workbench_protocol::base64_encode(&bytes)));
    }
    let key = (device.id.to_owned(), device.public_key.to_owned());
    let mut builds = st.apk.lock().expect("APK build lock");
    if route == "/apk/start" {
        let id = if let Some(active) = &builds.active {
            active.id.clone()
        } else {
            let id = id();
            let job_id = id.clone();
            let registered = st.register_job("apk", &id);
            let cancel = registered.cancellation();
            let active_cancel = cancel.clone();
            let state = st.clone();
            std::thread::Builder::new()
                .name("mobile-apk".into())
                .spawn(move || {
                    let _job = registered;
                    let result = build(&cancel, |stage| {
                        let mut builds = state.apk.lock().expect("APK build lock");
                        if !cancel.is_cancelled()
                            && builds
                                .active
                                .as_ref()
                                .is_some_and(|active| active.id == job_id)
                        {
                            builds.jobs.insert(job_id.clone(), Job::Building(stage));
                        }
                    });
                    let mut builds = state.apk.lock().expect("APK build lock");
                    if builds
                        .active
                        .as_ref()
                        .is_some_and(|active| active.id == job_id)
                    {
                        builds.active = None;
                    }
                    builds.jobs.insert(
                        job_id,
                        match result {
                            Ok(apk) => Job::Ready(Arc::new(apk)),
                            Err(error) => Job::Failed(format!("{error:#}")),
                        },
                    );
                    builds.prune();
                })?;
            builds.active = Some(ActiveBuild {
                id: id.clone(),
                cancel: active_cancel,
            });
            builds
                .jobs
                .insert(id.clone(), Job::Building("正在构建手机客户端"));
            id
        };
        builds.requests.insert(key.clone(), id);
        builds.prune();
    }
    let Some(id) = builds.requests.get(&key).cloned() else {
        ensure!(
            matches!(route, "/apk/status" | "/apk/received"),
            "此设备没有待接收的 APK"
        );
        return Ok(json!({"phase":"idle"}));
    };
    let job = &builds.jobs[&id];
    match route {
        "/apk/start" | "/apk/status" => Ok(match job {
            Job::Building(stage) => json!({"id":id,"phase":"building","stage":stage}),
            Job::Ready(apk) => json!({"id":id,"phase":"ready","size":apk.size,"hash":apk.hash}),
            Job::Failed(error) => json!({"id":id,"phase":"failed","error":error}),
        }),
        "/apk/received" => {
            ensure!(body["id"] == id, "此设备请求的构建已改变");
            let Job::Ready(_) = job else {
                bail!("APK 尚未就绪")
            };
            builds.requests.remove(&key);
            builds.prune();
            Ok(Value::Null)
        }
        _ => bail!("未知 APK 操作"),
    }
}
