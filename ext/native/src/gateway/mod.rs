mod chunks;
mod config;
pub(crate) mod crypto;
pub(crate) mod direct;
pub(crate) mod lan_discovery;
pub(crate) mod pool;
mod power;
mod room;
mod tunnel;
mod tunnel_ingress;

use crate::{
    remote_storage::{self, Device},
    state::{State, field},
};
use anyhow::{Context, Result, anyhow};
use chunks::PriorityClass;
use config::Config;
use direct::{DirectInbound, DirectPeerSender, DirectWsHost};
use lan_discovery::{BeaconIdentity, LanDiscovery};
use pool::{LocalPeerIdentity, PeerPool};
use power::PowerGuard;
use room::{Outbound, PreparedPair, RepoNotice, Room, Rpc};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, broadcast, mpsc, oneshot, watch},
    time::{self, Instant},
};
use tokio_tungstenite::tungstenite::Message;
use tunnel::{
    CloudflaredBinarySource, CloudflaredBinaryStatus, CloudflaredInstaller, CloudflaredSupervisor,
    TunnelRuntimeSnapshot, TunnelStateKind, resolve_cloudflared,
};
use tunnel_ingress::{TunnelIngressHost, TunnelPairRegistry};

#[derive(Clone)]
pub(crate) struct GatewayInstance {
    rt: tokio::runtime::Handle,
    commands: mpsc::Sender<Command>,
    pool: Arc<PeerPool>,
}

impl GatewayInstance {
    pub(crate) async fn request_route_async(&self, route: &str, mut body: Value) -> Result<Value> {
        if is_sync_pool_route(route) {
            return dispatch_sync_pool_route_async(&self.pool, route, body).await;
        }
        match route {
            "/peers/connect-pair" => return self.pool.connect_pair(&body).await,
            "/peers/upload-paths" => return self.pool.upload_local_paths(&body).await,
            "/peers/rpc" => {
                let (peer_id, inner_route, inner_body) = peer_rpc_params(&mut body)?;
                return self.pool.rpc(peer_id, inner_route, inner_body).await;
            }
            _ => {}
        }
        let (reply, rx) = oneshot::channel();
        self.commands
            .send(Command::Route {
                route: route.to_owned(),
                body,
                reply,
            })
            .await
            .context("网关已退出")?;
        rx.await.context("网关已退出")?
    }

    fn wait_on_rt<F, T>(&self, fut: F) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>> + Send + 'static,
        T: Send + 'static,
    {
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        self.rt.spawn(async move {
            let _ = done_tx.send(fut.await);
        });
        wait_blocking(move || done_rx.recv().context("网关异步任务异常退出")?)
    }

    pub(crate) fn request_route_sync(&self, route: &str, body: Value) -> Result<Value> {
        let inst = self.clone();
        let route = route.to_owned();
        self.wait_on_rt(async move { inst.request_route_async(&route, body).await })
    }

    pub(crate) fn peer_rpc_sync(&self, peer_id: &str, route: &str, body: Value) -> Result<Value> {
        let pool = self.pool.clone();
        let peer_id = peer_id.to_owned();
        let route = route.to_owned();
        self.wait_on_rt(async move { pool.rpc(&peer_id, &route, body).await })
    }

    async fn peer_rpc_async(&self, peer_id: &str, route: &str, body: Value) -> Result<Value> {
        let pool = self.pool.clone();
        let peer_id = peer_id.to_owned();
        let route = route.to_owned();
        // Dropping the set aborts the RPC and closes the reply receiver used for replay.
        let mut rpc = tokio::task::JoinSet::new();
        rpc.spawn_on(
            async move { pool.rpc(&peer_id, &route, body).await },
            &self.rt,
        );
        rpc.join_next()
            .await
            .expect("the gateway RPC was just spawned")
            .context("网关异步任务异常退出")?
    }

    pub(crate) fn peer_upload_sync(
        &self,
        peer_id: &str,
        route: &str,
        meta: Value,
        bytes: Vec<u8>,
    ) -> Result<Value> {
        let pool = self.pool.clone();
        let peer_id = peer_id.to_owned();
        let route = route.to_owned();
        self.wait_on_rt(async move { pool.upload_binary(&peer_id, &route, meta, bytes).await })
    }

    pub(crate) fn shutdown(self) {
        let Self { rt, commands, pool } = self;
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let pool_for_task = pool.clone();
        rt.spawn(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            if commands
                .send(Command::Shutdown { reply: reply_tx })
                .await
                .is_ok()
            {
                let _ = reply_rx.await;
            }
            pool_for_task.shutdown_async().await;
            drop(pool_for_task);
            let _ = done_tx.send(());
        });
        let _ = wait_blocking(move || {
            let _ = done_rx.recv();
            Ok(())
        });
        pool.shutdown();
        drop(pool);
    }
}

pub(crate) fn peer_rpc_params(body: &mut Value) -> Result<(&str, &str, Value)> {
    let inner_body = body
        .get_mut("body")
        .map(Value::take)
        .unwrap_or_else(|| json!({}));
    let peer_id = body
        .get("peerId")
        .or_else(|| body.get("pcId"))
        .and_then(Value::as_str)
        .context("缺少 peerId")?;
    let route = field(body, "route")?;
    Ok((peer_id, route, inner_body))
}

fn wait_blocking<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    if let Ok(handle) = tokio::runtime::Handle::try_current()
        && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
    {
        return tokio::task::block_in_place(f);
    }
    f()
}

#[derive(Default)]
struct GatewayRegistry {
    default: Option<Result<GatewayInstance, String>>,
    instances: HashMap<PathBuf, GatewayInstance>,
}

#[derive(Default)]
struct GatewayManager {
    init: Mutex<()>,
    registry: Mutex<GatewayRegistry>,
}

impl GatewayManager {
    fn repo_notice(
        &self,
        root: &str,
        requirement: &str,
        status: &'static str,
        excerpt: Option<String>,
    ) {
        let commands = self
            .registry
            .lock()
            .expect("gateway registry lock poisoned")
            .default
            .as_ref()
            .and_then(|res| res.as_ref().ok())
            .map(|inst| inst.commands.clone());
        if let Some(commands) = commands
            && commands
                .try_send(Command::Notice {
                    root: root.into(),
                    requirement: requirement.into(),
                    status,
                    excerpt,
                })
                .is_err()
        {
            log::warn!("通知队列不可用");
        }
    }

    fn start(&self, st: Arc<State>) {
        st.set_peer_transport(Arc::new(crate::bridge::GatewayPeerTransport));
        let dir = st.dir.clone();
        {
            let mut reg = self
                .registry
                .lock()
                .expect("gateway registry lock poisoned");
            if let Some(existing) = reg.default.as_ref() {
                if let Ok(inst) = existing {
                    let inst = inst.clone();
                    reg.instances.insert(dir, inst);
                }
                return;
            }
        }
        let _init = self.init.lock().expect("gateway init lock poisoned");
        {
            let mut reg = self
                .registry
                .lock()
                .expect("gateway registry lock poisoned");
            if let Some(existing) = reg.default.as_ref() {
                if let Ok(inst) = existing {
                    let inst = inst.clone();
                    reg.instances.insert(dir, inst);
                }
                return;
            }
        }
        let bind = default_direct_bind();
        let res = launch_instance(st, bind, true).map_err(|e| e.to_string());
        let mut reg = self
            .registry
            .lock()
            .expect("gateway registry lock poisoned");
        if let Ok(inst) = &res {
            reg.instances.insert(dir, inst.clone());
        }
        reg.default = Some(res);
    }

    fn shutdown(&self) {
        let _init = self.init.lock().expect("gateway init lock poisoned");
        let mut to_stop = Vec::new();
        {
            let mut reg = self
                .registry
                .lock()
                .expect("gateway registry lock poisoned");
            let default_inst = reg.default.take().and_then(Result::ok);
            if let Some(inst) = default_inst {
                reg.instances
                    .retain(|_, existing| !Arc::ptr_eq(&existing.pool, &inst.pool));
                to_stop.push(inst);
            }
            for (_, inst) in reg.instances.drain() {
                if !to_stop
                    .iter()
                    .any(|queued| Arc::ptr_eq(&queued.pool, &inst.pool))
                {
                    to_stop.push(inst);
                }
            }
        }
        for inst in to_stop {
            inst.shutdown();
        }
    }

    fn default_instance(&self) -> Result<GatewayInstance> {
        self.registry
            .lock()
            .expect("gateway registry lock poisoned")
            .default
            .as_ref()
            .context("网关未启动")?
            .as_ref()
            .cloned()
            .map_err(|e| anyhow!("{e}"))
    }

    fn instance_for(&self, st: &State) -> Option<GatewayInstance> {
        let reg = self
            .registry
            .lock()
            .expect("gateway registry lock poisoned");
        if let Some(inst) = reg.instances.get(&st.dir) {
            return Some(inst.clone());
        }
        reg.default.as_ref().and_then(|r| r.as_ref().ok().cloned())
    }

    fn resolve_instance(&self, st: &State) -> Result<GatewayInstance> {
        let reg = self
            .registry
            .lock()
            .expect("gateway registry lock poisoned");
        if let Some(inst) = reg.instances.get(&st.dir) {
            return Ok(inst.clone());
        }
        reg.default
            .as_ref()
            .context("网关未启动")?
            .as_ref()
            .cloned()
            .map_err(|e| anyhow!("{e}"))
    }
}

static GLOBAL_GATEWAY: LazyLock<GatewayManager> = LazyLock::new(GatewayManager::default);

enum Command {
    Notice {
        root: String,
        requirement: String,
        status: &'static str,
        excerpt: Option<String>,
    },
    Route {
        route: String,
        body: Value,
        reply: oneshot::Sender<Result<Value>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

enum CommandOutcome {
    Continue,
    Shutdown(oneshot::Sender<()>),
}

pub(crate) fn repo_notice(
    root: &str,
    requirement: &str,
    status: &'static str,
    excerpt: Option<String>,
) {
    GLOBAL_GATEWAY.repo_notice(root, requirement, status, excerpt);
}

fn session_goal(st: &State, requirement: &str) -> Option<String> {
    st.read_snapshot(|db| {
        Ok(db
            .query_row("SELECT goal FROM sessions WHERE id=?", [requirement], |r| {
                r.get::<_, String>(0)
            })
            .optional()?)
    })
    .ok()
    .flatten()
    .map(|goal| goal.split_whitespace().collect::<Vec<_>>().join(" "))
    .filter(|goal| !goal.is_empty())
}

fn repo_name(root: &str) -> &str {
    let trimmed = root.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(root)
}

fn format_notice_title(root: &str, goal: Option<&str>) -> String {
    let repo = repo_name(root);
    let goal = goal.map(str::trim).filter(|s| !s.is_empty());
    match (repo.is_empty(), goal) {
        (false, Some(goal)) => format!("{repo} / {goal}"),
        (false, None) => repo.to_owned(),
        (true, Some(goal)) => goal.to_owned(),
        (true, None) => "Avaloon".to_owned(),
    }
}

fn format_notice_body(status: &str, excerpt: Option<&str>) -> String {
    match excerpt.map(str::trim).filter(|s| !s.is_empty()) {
        Some(excerpt) => format!("{status}：{excerpt}"),
        None => status.to_owned(),
    }
}

fn handle_notice(
    room: &mut Room,
    st: &State,
    cfg: &Config,
    root: String,
    requirement: String,
    status: &'static str,
    excerpt: Option<String>,
) {
    if !room.has_active_peers() {
        return;
    }
    let goal = session_goal(st, &requirement);
    let title = format_notice_title(&root, goal.as_deref());
    let body = format_notice_body(status, excerpt.as_deref());
    room.notice(
        st,
        &cfg.pc,
        RepoNotice {
            root,
            req: requirement,
            title,
            body,
        },
    );
}

pub(crate) fn start(st: Arc<State>) {
    GLOBAL_GATEWAY.start(st);
}

pub(crate) fn shutdown() {
    GLOBAL_GATEWAY.shutdown();
}

fn default_direct_bind() -> SocketAddr {
    std::env::var("WORKBENCH_DIRECT_BIND")
        .ok()
        .and_then(|s| s.parse::<SocketAddr>().ok())
        .unwrap_or_else(|| SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
}

struct LanServices {
    bind: SocketAddr,
    enable_udp: bool,
    discovery: Arc<LanDiscovery>,
    host: Option<(DirectWsHost, mpsc::Receiver<DirectInbound>)>,
}

impl LanServices {
    async fn stop(&mut self) {
        self.discovery.stop().await;
        if let Some((mut host, _)) = self.host.take() {
            host.stop().await;
        }
    }

    async fn configure(&mut self, cfg: &Config, st: &State) {
        if !cfg.enabled {
            self.stop().await;
            return;
        }

        // Room resets on configure. Discard events queued by the previous connections.
        let (tx, rx) = mpsc::channel(64);
        let host = if let Some((mut host, _)) = self.host.take() {
            host.restart(cfg, tx).await;
            host
        } else {
            match DirectWsHost::bind(self.bind, cfg, tx).await {
                Ok(host) => host,
                Err(e) => {
                    log::warn!("直连监听绑定失败: {e}");
                    return;
                }
            }
        };
        if self.enable_udp {
            self.discovery
                .start(
                    &cfg.name,
                    host.local_addr().port(),
                    host.endpoints().first().cloned(),
                    st.events.clone(),
                )
                .await;
        }
        self.host = Some((host, rx));
    }

    fn endpoints(&self) -> Vec<String> {
        self.host
            .as_ref()
            .map(|(host, _)| host.endpoints().to_vec())
            .unwrap_or_default()
    }

    fn is_running(&self) -> bool {
        self.host.is_some()
    }

    async fn recv(&mut self) -> Option<DirectInbound> {
        self.host.as_mut()?.1.recv().await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InboundSource {
    Lan,
    Tunnel,
}

struct TunnelServices {
    state_dir: PathBuf,
    pair_registry: TunnelPairRegistry,
    installer: CloudflaredInstaller,
    supervisor: CloudflaredSupervisor,
    supervisor_rx: watch::Receiver<TunnelRuntimeSnapshot>,
    ingress: Option<(TunnelIngressHost, mpsc::Receiver<DirectInbound>)>,
    binary_status: CloudflaredBinaryStatus,
    installing: bool,
    install_error: Option<String>,
    ingress_error: Option<String>,
    install_done_tx: mpsc::Sender<Result<CloudflaredBinaryStatus>>,
    install_done_rx: mpsc::Receiver<Result<CloudflaredBinaryStatus>>,
}

impl TunnelServices {
    fn new(state_dir: PathBuf, installer: CloudflaredInstaller) -> Self {
        let pair_registry = TunnelPairRegistry::new();
        let supervisor = CloudflaredSupervisor::new();
        let supervisor_rx = supervisor.subscribe();
        let (install_done_tx, install_done_rx) = mpsc::channel(4);
        Self {
            state_dir,
            pair_registry,
            installer,
            supervisor,
            supervisor_rx,
            ingress: None,
            binary_status: CloudflaredBinaryStatus::default(),
            installing: false,
            install_error: None,
            ingress_error: None,
            install_done_tx,
            install_done_rx,
        }
    }

    fn pair_registry(&self) -> TunnelPairRegistry {
        self.pair_registry.clone()
    }

    fn is_running(&self) -> bool {
        self.ingress.is_some()
    }

    fn is_online(&self) -> bool {
        self.ingress.is_some()
            && self.ingress_error.is_none()
            && self.supervisor.snapshot().state == TunnelStateKind::Connected
    }

    async fn stop_ingress(&mut self) {
        self.pair_registry.clear();
        if let Some((mut host, _)) = self.ingress.take() {
            host.stop().await;
        }
    }

    async fn stop(&mut self) {
        self.supervisor.stop().await;
        self.stop_ingress().await;
        self.ingress_error = None;
    }

    async fn probe_binary(&mut self, cfg: &Config) {
        let custom =
            (!cfg.cloudflared_path.is_empty()).then(|| Path::new(cfg.cloudflared_path.as_str()));
        self.binary_status = resolve_cloudflared(&self.state_dir, custom).await;
    }

    async fn start_runtime(&mut self, cfg: &Config) {
        self.ingress_error = None;
        if !cfg.enabled || !cfg.tunnel_configured() {
            self.supervisor.stop().await;
            self.stop_ingress().await;
            return;
        }

        if !self.binary_status.installed {
            self.supervisor.stop().await;
            self.stop_ingress().await;
            self.ingress_error = Some(
                self.binary_status
                    .error
                    .clone()
                    .unwrap_or_else(|| "未找到 cloudflared，请先下载或配置路径".to_owned()),
            );
            return;
        }
        let Some(bin_path) = self.binary_status.path.clone() else {
            self.supervisor.stop().await;
            self.stop_ingress().await;
            self.ingress_error = Some("未找到 cloudflared，请先下载或配置路径".to_owned());
            return;
        };

        // Room resets on configure. Discard events queued by previous Tunnel connections.
        let (tx, rx) = mpsc::channel(64);
        let ticket = cfg.direct_only_ticket("client");
        let same_port = self
            .ingress
            .as_ref()
            .is_some_and(|(host, _)| host.local_addr().port() == cfg.tunnel_port);
        if same_port {
            if let Some((mut host, _)) = self.ingress.take() {
                host.restart(cfg.pc.clone(), ticket, tx).await;
                self.ingress = Some((host, rx));
            }
        } else {
            self.stop_ingress().await;
            match TunnelIngressHost::bind(
                cfg.tunnel_port,
                cfg.pc.clone(),
                ticket,
                self.pair_registry.clone(),
                tx,
            )
            .await
            {
                Ok(host) => {
                    self.ingress = Some((host, rx));
                }
                Err(err) => {
                    self.supervisor.stop().await;
                    self.ingress_error = Some(format!("{err:#}"));
                    log::warn!("Tunnel 回环入口绑定失败: {err:#}");
                    return;
                }
            }
        }

        if let Err(err) = self.supervisor.start(&bin_path, cfg.tunnel_token()).await {
            self.supervisor.stop().await;
            self.stop_ingress().await;
            self.ingress_error = Some(format!("{err:#}"));
            log::warn!("启动 cloudflared 托管进程失败: {err:#}");
        }
    }

    async fn configure(&mut self, cfg: &Config) {
        self.probe_binary(cfg).await;
        self.start_runtime(cfg).await;
    }

    fn trigger_install(&mut self, st: &State) {
        if self.installing || self.installer.is_installing() {
            self.installing = true;
            return;
        }
        self.installing = true;
        self.install_error = None;
        st.notify("remote");
        let done_tx = self.install_done_tx.clone();
        let installer = self.installer.clone();
        tokio::spawn(async move {
            let result = installer.install().await;
            let _ = done_tx.send(result).await;
        });
    }

    async fn finish_install(
        &mut self,
        result: Result<CloudflaredBinaryStatus>,
        cfg: &Config,
        st: &State,
    ) {
        self.installing = false;
        match result {
            Ok(status) => {
                self.install_error = None;
                if cfg.cloudflared_path.is_empty() {
                    self.binary_status = status;
                } else {
                    self.probe_binary(cfg).await;
                }
                if cfg.enabled
                    && cfg.tunnel_configured()
                    && (!self.is_online()
                        || self.binary_status.source == Some(CloudflaredBinarySource::Managed))
                {
                    self.start_runtime(cfg).await;
                }
            }
            Err(err) => {
                self.install_error = Some(format!("{err:#}"));
            }
        }
        st.notify("remote");
    }

    fn status_json(&self, cfg: &Config) -> Value {
        let snap = self.supervisor.snapshot();
        let configured = cfg.tunnel_configured();
        let port = self
            .ingress
            .as_ref()
            .map(|(host, _)| host.local_addr().port())
            .unwrap_or(cfg.tunnel_port);
        let origin_url = format!("http://127.0.0.1:{port}");
        let state = if self.ingress_error.is_some() {
            TunnelStateKind::Error
        } else if !cfg.enabled || !configured {
            TunnelStateKind::Stopped
        } else {
            snap.state
        };
        let online = self.is_online();
        let active_connections = if self.ingress_error.is_some() || !cfg.enabled || !configured {
            0
        } else {
            snap.active_connections
        };
        let error = self
            .ingress_error
            .clone()
            .or(snap.last_error)
            .or_else(|| self.binary_status.error.clone());
        let installing = self.installing || self.installer.is_installing();

        json!({
            "configured": configured,
            "state": state,
            "online": online,
            "domain": cfg.tunnel_domain,
            "port": port,
            "originUrl": origin_url,
            "activeConnections": active_connections,
            "error": error,
            "binary": {
                "available": self.binary_status.installed,
                "path": self.binary_status.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "version": self.binary_status.version,
                "source": self.binary_status.source,
                "installing": installing,
                "installError": self.install_error,
            },
        })
    }
}

fn launch_instance(
    st: Arc<State>,
    direct_bind: SocketAddr,
    enable_udp_lan: bool,
) -> Result<GatewayInstance> {
    let installer = CloudflaredInstaller::new(st.dir.clone());
    launch_instance_with_tunnel(st, direct_bind, enable_udp_lan, installer)
}

fn launch_instance_with_tunnel(
    st: Arc<State>,
    direct_bind: SocketAddr,
    enable_udp_lan: bool,
    installer: CloudflaredInstaller,
) -> Result<GatewayInstance> {
    let cfg = Config::load(&st)?;
    let rt = crate::process::runtime()?;
    let handle = rt.clone();
    let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<GatewayInstance>>(1);

    rt.spawn(async move {
        let (tx, rx) = mpsc::channel(64);
        let pk_hex = cfg.public_key_hex();
        let beacon_id = BeaconIdentity {
            pc_id: cfg.pc.clone(),
            name: cfg.name.clone(),
            ws_port: 0,
            pk_fingerprint: pk_hex.get(..16).unwrap_or(&pk_hex).to_owned(),
            endpoint_hint: None,
        };
        let mut lan = LanServices {
            bind: direct_bind,
            enable_udp: enable_udp_lan,
            discovery: Arc::new(LanDiscovery::disabled(beacon_id)),
            host: None,
        };
        lan.configure(&cfg, &st).await;
        let mut tunnel = TunnelServices::new(st.dir.clone(), installer);
        tunnel.configure(&cfg).await;
        let local_id = LocalPeerIdentity::from_config(&cfg, lan.endpoints());
        let pool_st = st.clone();
        let pool_rt = handle.clone();
        let pool_lan = lan.discovery.clone();
        let pool = match tokio::task::spawn_blocking(move || {
            PeerPool::new(pool_st, pool_rt, local_id, pool_lan)
        })
        .await
        {
            Ok(pool) => pool,
            Err(e) => {
                tunnel.stop().await;
                lan.stop().await;
                let _ = init_tx.send(Err(anyhow!("初始化节点连接池失败: {e}")));
                return;
            }
        };
        let inst = GatewayInstance {
            rt: handle,
            commands: tx,
            pool: pool.clone(),
        };
        if init_tx.send(Ok(inst)).is_err() {
            tunnel.stop().await;
            lan.stop().await;
            pool.shutdown_async().await;
            drop(pool);
            return;
        }
        run_gateway(st, cfg, rx, lan, tunnel, pool).await;
    });

    wait_blocking(move || init_rx.recv().context("网关初始化任务异常退出")?)
}

fn default_instance() -> Result<GatewayInstance> {
    GLOBAL_GATEWAY.default_instance()
}

fn instance_for(st: &State) -> Option<GatewayInstance> {
    GLOBAL_GATEWAY.instance_for(st)
}

fn resolve_instance(st: &State) -> Result<GatewayInstance> {
    GLOBAL_GATEWAY.resolve_instance(st)
}

fn is_sync_pool_route(route: &str) -> bool {
    matches!(
        route,
        "/peers/list"
            | "/peers/overview"
            | "/peers/configure"
            | "/peers/accept-intro"
            | "/peers/approve-outbound"
            | "/peers/cancel-outbound"
    )
}

async fn dispatch_sync_pool_route_async(
    pool: &Arc<PeerPool>,
    route: &str,
    body: Value,
) -> Result<Value> {
    let pool = pool.clone();
    let route = route.to_owned();
    tokio::task::spawn_blocking(move || {
        dispatch_sync_pool_route(&pool, &route, &body)
            .expect("sync pool route matched before dispatch")
    })
    .await
    .context("网关异步任务异常退出")?
}

fn dispatch_sync_pool_route(
    pool: &Arc<PeerPool>,
    route: &str,
    body: &Value,
) -> Option<Result<Value>> {
    match route {
        "/peers/list" => Some(pool.sync_and_list_peers()),
        "/peers/overview" => {
            let overview = enrich_overview_roots(
                pool.sync_and_owner_overview(),
                body.get("root").and_then(Value::as_str),
            );
            Some(Ok(json!({ "peers": overview })))
        }
        "/peers/configure" => Some(pool.configure_peer(body)),
        "/peers/accept-intro" => Some(pool.accept_introduction(body)),
        "/peers/approve-outbound" => Some(pool.approve_outbound(body)),
        "/peers/cancel-outbound" => Some(pool.cancel_outbound(body)),
        _ => None,
    }
}

pub(crate) fn request_route(route: &str, body: Value) -> Result<Value> {
    default_instance()?.request_route_sync(route, body)
}

fn enrich_overview_roots(items: Vec<Value>, root_hint: Option<&str>) -> Vec<Value> {
    let Some(root) = root_hint.map(str::trim).filter(|s| !s.is_empty()) else {
        return items;
    };
    items
        .into_iter()
        .map(|mut item| {
            let matched = item
                .get("repoOverrides")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter().find_map(|entry| {
                        (entry.get("localRoot").and_then(Value::as_str) == Some(root))
                            .then(|| entry.get("remoteRoot").and_then(Value::as_str))
                            .flatten()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                });
            if let Some(remote_root) = matched {
                item["matchedRoot"] = json!(remote_root);
                item["repoMatched"] = json!(true);
            }
            item
        })
        .collect()
}

pub(crate) fn peers_overview(st: &State, root_hint: Option<&str>) -> Vec<Value> {
    let raw = if let Some(inst) = instance_for(st) {
        inst.pool.sync_and_owner_overview()
    } else {
        pool::fallback_owner_peers_from_db(st)
    };
    enrich_overview_roots(raw, root_hint)
}

pub(crate) fn online_owner_peers(st: &State) -> Vec<Value> {
    peers_overview(st, None)
        .into_iter()
        .filter(|p| p["online"] == true)
        .collect()
}

pub(crate) fn request_route_for(st: &State, route: &str, body: Value) -> Result<Value> {
    resolve_instance(st)?.request_route_sync(route, body)
}

pub(crate) async fn request_route_for_async(st: &State, route: &str, body: Value) -> Result<Value> {
    resolve_instance(st)?.request_route_async(route, body).await
}

pub(crate) fn peer_rpc_for(st: &State, peer_id: &str, route: &str, body: Value) -> Result<Value> {
    resolve_instance(st)?.peer_rpc_sync(peer_id, route, body)
}

pub(crate) async fn peer_rpc_for_async(
    st: &State,
    peer_id: &str,
    route: &str,
    body: Value,
) -> Result<Value> {
    resolve_instance(st)?
        .peer_rpc_async(peer_id, route, body)
        .await
}

pub(crate) fn peer_upload_binary_for(
    st: &State,
    peer_id: &str,
    route: &str,
    meta: Value,
    bytes: Vec<u8>,
) -> Result<Value> {
    resolve_instance(st)?.peer_upload_sync(peer_id, route, meta, bytes)
}

pub(crate) async fn peer_upload_binary_for_async(
    st: &State,
    peer_id: &str,
    route: &str,
    meta: Value,
    bytes: Vec<u8>,
) -> Result<Value> {
    resolve_instance(st)?
        .pool
        .upload_binary(peer_id, route, meta, bytes)
        .await
}

struct PairCompletion {
    body: Value,
    prepared: Result<PreparedPair>,
    reply: oneshot::Sender<Result<Value>>,
}

fn sync_tunnel_online(room: &mut Room, tunnel: &TunnelServices) {
    let was_online = room.online;
    let is_online = tunnel.is_online();
    if was_online && !is_online {
        room.on_tunnel_offline();
    } else {
        room.online = is_online;
    }
}

async fn enrich_remote_status(
    mut status: Value,
    lan: Option<&LanDiscovery>,
    tunnel: Option<&TunnelServices>,
    cfg: &Config,
    pool: Option<&Arc<PeerPool>>,
) -> Value {
    if let Some(lan) = lan {
        status["lanPeers"] = json!(lan.peers());
        status["lanDiscovery"] = json!(lan.running());
    }
    if let Some(tunnel) = tunnel {
        let tunnel_status = tunnel.status_json(cfg);
        status["online"] = tunnel_status["online"].clone();
        status["tunnel"] = tunnel_status;
    }
    if let Some(pool) = pool {
        let pool_blocking = pool.clone();
        let peers = tokio::task::spawn_blocking(move || pool_blocking.peer_summaries())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        status["peers"] = json!(peers);
        status["introductions"] = json!(pool.pending_introductions_json());
        status["outboundPending"] = pool.outbound_pending_json();
    }
    status
}

#[allow(clippy::too_many_arguments)]
async fn local_with_services(
    cmd: Command,
    room: &mut Room,
    st: &State,
    cfg: &mut Config,
    lan: Option<&mut LanServices>,
    tunnel: Option<&mut TunnelServices>,
    pool: Option<&Arc<PeerPool>>,
    pair_tx: Option<&mpsc::Sender<PairCompletion>>,
    power: &PowerGuard,
) -> CommandOutcome {
    match cmd {
        Command::Shutdown { reply } => CommandOutcome::Shutdown(reply),
        Command::Notice {
            root,
            requirement,
            status,
            excerpt,
        } => {
            handle_notice(room, st, cfg, root, requirement, status, excerpt);
            CommandOutcome::Continue
        }
        Command::Route { route, body, reply } => {
            if let Some(tunnel) = tunnel.as_deref() {
                sync_tunnel_online(room, tunnel);
            }
            if route == "/remote/pair"
                && let Some(pair_tx) = pair_tx
            {
                let (token, url) = match room.prepare_pair_url(cfg) {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        return CommandOutcome::Continue;
                    }
                };
                let pair_tx = pair_tx.clone();
                tokio::spawn(async move {
                    let prepared = tokio::task::spawn_blocking(move || {
                        let qr = room::encode_pair_qr(&url)?;
                        Ok(PreparedPair { token, url, qr })
                    })
                    .await
                    .context("二维码生成任务异常退出")
                    .and_then(|res| res);
                    let _ = pair_tx
                        .send(PairCompletion {
                            body,
                            prepared,
                            reply,
                        })
                        .await;
                });
                return CommandOutcome::Continue;
            }
            let res =
                exec_local_route(&route, &body, None, room, st, cfg, lan, tunnel, pool, power)
                    .await;
            let _ = reply.send(res);
            CommandOutcome::Continue
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn complete_pair(
    done: PairCompletion,
    room: &mut Room,
    st: &State,
    cfg: &mut Config,
    lan: Option<&mut LanServices>,
    tunnel: Option<&mut TunnelServices>,
    pool: Option<&Arc<PeerPool>>,
    power: &PowerGuard,
) {
    let res = match done.prepared {
        Ok(prepared) => {
            exec_local_route(
                "/remote/pair",
                &done.body,
                Some(prepared),
                room,
                st,
                cfg,
                lan,
                tunnel,
                pool,
                power,
            )
            .await
        }
        Err(err) => Err(err),
    };
    let _ = done.reply.send(res);
}

#[allow(clippy::too_many_arguments)]
async fn exec_local_route(
    route: &str,
    body: &Value,
    mut prepared_pair: Option<PreparedPair>,
    room: &mut Room,
    st: &State,
    cfg: &mut Config,
    mut lan: Option<&mut LanServices>,
    mut tunnel: Option<&mut TunnelServices>,
    pool: Option<&Arc<PeerPool>>,
    power: &PowerGuard,
) -> Result<Value> {
    if let Some(pool) = pool
        && is_sync_pool_route(route)
    {
        return dispatch_sync_pool_route_async(pool, route, body.clone()).await;
    }

    if let Some(tunnel) = tunnel.as_deref() {
        sync_tunnel_online(room, tunnel);
    }

    if route == "/remote/tunnel/install" {
        room.expire(st, std::time::Instant::now())?;
        if let Some(tunnel) = tunnel.as_mut() {
            tunnel.trigger_install(st);
        }
        let status = room.status(st, cfg)?;
        return Ok(enrich_remote_status(
            status,
            lan.map(|lan| lan.discovery.as_ref()),
            tunnel.as_deref(),
            cfg,
            pool,
        )
        .await);
    }

    if route == "/remote/pair" && prepared_pair.is_none() {
        let (token, url) = room.prepare_pair_url(cfg)?;
        let qr = tokio::task::spawn_blocking(move || {
            let qr = room::encode_pair_qr(&url)?;
            Ok::<PreparedPair, anyhow::Error>(PreparedPair { token, url, qr })
        })
        .await
        .context("二维码生成任务异常退出")??;
        prepared_pair = Some(qr);
    }

    let required = match route {
        "/remote/configure" => body["enabled"].as_bool().map(|v| v && cfg.prevent_sleep),
        "/remote/background" => body["preventSleep"].as_bool().map(|v| v && cfg.enabled),
        _ => None,
    };
    if let Some(required) = required {
        power.set(required)?;
    }
    let mut status = room.local(st, cfg, route, body, prepared_pair);
    if required.is_some() && status.is_err() {
        power.set(cfg.enabled && cfg.prevent_sleep)?;
    }
    if route == "/remote/configure" && room.reconnect {
        if let Some(lan) = lan.as_mut() {
            lan.configure(cfg, st).await;
            room.set_direct_endpoints(lan.endpoints());
            if let Ok(status) = &mut status {
                status["directEndpoints"] = json!(room.direct_endpoints);
            }
        }
        if let Some(tunnel) = tunnel.as_mut() {
            tunnel.configure(cfg).await;
            room.online = tunnel.is_online();
            if let Ok(status) = &mut status {
                status["online"] = json!(room.online);
            }
        }
        if let Some(pool) = pool {
            pool.update_local_identity(LocalPeerIdentity::from_config(
                cfg,
                room.direct_endpoints.clone(),
            ));
        }
    }
    if room.mutual_peer_updated {
        room.mutual_peer_updated = false;
        if let Some(pool) = pool {
            pool.sync_workers_async().await;
        }
    }
    Ok(enrich_remote_status(
        status?,
        lan.map(|lan| lan.discovery.as_ref()),
        tunnel.as_deref(),
        cfg,
        pool,
    )
    .await)
}

async fn run_gateway(
    st: Arc<State>,
    mut cfg: Config,
    mut commands: mpsc::Receiver<Command>,
    mut lan: LanServices,
    mut tunnel: TunnelServices,
    pool: Arc<PeerPool>,
) {
    let power = PowerGuard::new();
    if let Err(e) = power.set(cfg.enabled && cfg.prevent_sleep) {
        log::warn!("恢复防睡眠设置失败: {e}");
    }
    let limits = RpcLimits {
        requests: Arc::new(Semaphore::new(32)),
        controls: Arc::new(Semaphore::new(8)),
    };
    let mut room = Room::with_pair_registry(tunnel.pair_registry());
    room.enable_offload();
    room.set_direct_endpoints(lan.endpoints());
    room.online = tunnel.is_online();
    let mut direct_senders: HashMap<String, DirectPeerSender> = HashMap::new();
    let mut conn_sources: HashMap<String, InboundSource> = HashMap::new();
    let (replies, mut completed) = mpsc::channel::<Reply>(32);
    let (pair_tx, mut pair_rx) = mpsc::channel::<PairCompletion>(16);
    let mut feed = st.events.subscribe();
    let mut terminal_feed = st.terminal_events.subscribe();
    let mut stream_feed = st.stream_events.subscribe();
    let mut coalescer = EventCoalescer::default();
    let mut tick = time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    let shutdown_reply = loop {
        room.reconnect = false;
        for rpc in room.pump_all_peers(&st, false) {
            let _ = dispatch(rpc, &mut room, &st, &limits, &replies);
        }
        drain_direct_only(
            &mut room,
            &st,
            &mut direct_senders,
            Some(&mut conn_sources),
            &pool,
        );
        let has_offload = room.has_pending_offload();
        let direct_inbound_paused = room.is_direct_inbound_backpressured();
        let lan_running = lan.is_running();
        let tunnel_running = tunnel.is_running();
        let flush_deadline = coalescer.deadline();

        tokio::select! {
            biased;
            cmd = commands.recv() => {
                let Some(cmd) = cmd else {
                    break None;
                };
                if let CommandOutcome::Shutdown(reply) = local_with_services(
                    cmd,
                    &mut room,
                    &st,
                    &mut cfg,
                    Some(&mut lan),
                    Some(&mut tunnel),
                    Some(&pool),
                    Some(&pair_tx),
                    &power,
                )
                .await
                {
                    break Some(reply);
                }
            }
            Some(done) = pair_rx.recv() => {
                complete_pair(
                    done,
                    &mut room,
                    &st,
                    &mut cfg,
                    Some(&mut lan),
                    Some(&mut tunnel),
                    Some(&pool),
                    &power,
                )
                .await;
            }
            Ok(()) = tunnel.supervisor_rx.changed() => {
                sync_tunnel_online(&mut room, &tunnel);
                st.notify("remote");
            }
            Some(install_res) = tunnel.install_done_rx.recv() => {
                tunnel.finish_install(install_res, &cfg, &st).await;
                sync_tunnel_online(&mut room, &tunnel);
            }
            _ = tick.tick() => {
                let _ = room.expire(&st, std::time::Instant::now());
            }
            Some(done) = room.recv_offload(), if has_offload => {
                for rpc in room.finish_offload(&st, done, false) {
                    let _ = dispatch(rpc, &mut room, &st, &limits, &replies);
                }
            }
            Some(d_evt) = lan.recv(), if !direct_inbound_paused && lan_running => {
                handle_direct_event_from(
                    InboundSource::Lan,
                    d_evt,
                    &mut room,
                    &mut direct_senders,
                    &mut conn_sources,
                    &st,
                    &cfg,
                    &limits,
                    &replies,
                );
            }
            Some(t_evt) = async {
                match &mut tunnel.ingress {
                    Some((_, rx)) => rx.recv().await,
                    None => None,
                }
            }, if !direct_inbound_paused && tunnel_running => {
                handle_direct_event_from(
                    InboundSource::Tunnel,
                    t_evt,
                    &mut room,
                    &mut direct_senders,
                    &mut conn_sources,
                    &st,
                    &cfg,
                    &limits,
                    &replies,
                );
            }
            Some((conn, t, id, result)) = completed.recv() => {
                let _ = room.reply(&st, &conn, t, id, result);
            }
            term = terminal_feed.recv() => {
                match term {
                    Ok(evt) => {
                        let _ = room.terminal_event(&st, &evt);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let _ = room.terminal_lagged(&st);
                    }
                    Err(broadcast::error::RecvError::Closed) => break None,
                }
            }
            stream = stream_feed.recv() => {
                match stream {
                    Ok(evt) => {
                        let _ = room.stream_event(&st, &evt);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let _ = room.stream_lagged(&st);
                    }
                    Err(broadcast::error::RecvError::Closed) => break None,
                }
            }
            _ = async {
                if let Some(deadline) = flush_deadline {
                    time::sleep_until(deadline).await;
                }
            }, if flush_deadline.is_some() => {
                for topic in coalescer.flush(Instant::now()) {
                    let _ = room.event(&st, &topic);
                }
            }
            event = feed.recv() => match event {
                Ok(topic) => {
                    if let Some(immediate) = coalescer.push(&topic, Instant::now()) {
                        let _ = room.event(&st, &immediate);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let Some(immediate) = coalescer.push("*", Instant::now()) {
                        let _ = room.event(&st, &immediate);
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break None,
            }
        }
    };

    tunnel.stop().await;
    lan.stop().await;
    drop(direct_senders);
    drop(conn_sources);
    drop(room);
    pool.shutdown_async().await;
    drop(pool);
    let _ = power.set(false);
    drop(power);
    if let Some(reply) = shutdown_reply {
        let _ = reply.send(());
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_direct_event_from(
    source: InboundSource,
    evt: DirectInbound,
    room: &mut Room,
    direct_senders: &mut HashMap<String, DirectPeerSender>,
    conn_sources: &mut HashMap<String, InboundSource>,
    st: &Arc<State>,
    cfg: &Config,
    limits: &RpcLimits,
    replies: &mpsc::Sender<Reply>,
) {
    match evt {
        DirectInbound::Connected {
            conn,
            sender,
            lan_pair_only,
        } => {
            if direct_senders.contains_key(&conn)
                || !room.mark_direct_conn(&conn, true, lan_pair_only)
            {
                let _ = sender.send(PriorityClass::P0Control, Message::Close(None));
                return;
            }
            direct_senders.insert(conn.clone(), sender);
            conn_sources.insert(conn.clone(), source);
            let _ = room.incoming(
                st,
                cfg,
                &json!({"kind": "peer_state", "conn": conn, "online": true}),
            );
        }
        DirectInbound::Disconnected { conn } => {
            if conn_sources.get(&conn) != Some(&source) {
                return;
            }
            conn_sources.remove(&conn);
            if direct_senders.remove(&conn).is_none() {
                return;
            }
            room.mark_direct_conn(&conn, false, false);
            let _ = room.incoming(
                st,
                cfg,
                &json!({"kind": "peer_state", "conn": conn, "online": false}),
            );
        }
        DirectInbound::Text { value } => {
            if value["conn"].as_str().is_some_and(|id| {
                conn_sources.get(id) == Some(&source) && direct_senders.contains_key(id)
            }) && let Ok(Some(rpc)) = room.incoming(st, cfg, &value)
            {
                let _ = dispatch(rpc, room, st, limits, replies);
            }
        }
        DirectInbound::Binary { bytes } => {
            if bytes.get(..16).is_some_and(|id| {
                let conn = hex::encode(id);
                conn_sources.get(&conn) == Some(&source) && direct_senders.contains_key(&conn)
            }) && let Ok(Some(rpc)) = room.incoming_binary(st, cfg, bytes)
            {
                let _ = dispatch(rpc, room, st, limits, replies);
            }
        }
    }
}

fn sync_room_direct_state(
    room: &mut Room,
    st: &State,
    direct_senders: &mut HashMap<String, DirectPeerSender>,
    mut conn_sources: Option<&mut HashMap<String, InboundSource>>,
    pool: &Arc<PeerPool>,
) {
    for evicted in room.evicted_direct_conns.drain(..) {
        if let Some(sources) = conn_sources.as_deref_mut() {
            sources.remove(&evicted);
        }
        if let Some(sender) = direct_senders.remove(&evicted) {
            let _ = sender.send(PriorityClass::P1Interactive, Message::Close(None));
        }
    }
    let closed_conns: Vec<String> = direct_senders
        .iter()
        .filter_map(|(conn, sender)| sender.is_closed().then(|| conn.clone()))
        .collect();
    for conn in closed_conns {
        if let Some(sources) = conn_sources.as_deref_mut() {
            sources.remove(&conn);
        }
        direct_senders.remove(&conn);
        room.disconnect_direct_peer(st, &conn);
    }
    if room.mutual_peer_updated {
        room.mutual_peer_updated = false;
        pool.spawn_sync_workers();
    }
}

fn try_route_direct_outbound(
    msg: Outbound,
    direct_senders: &HashMap<String, DirectPeerSender>,
) -> Option<Outbound> {
    if direct_senders.is_empty() {
        return Some(msg);
    }
    match msg {
        Outbound::Text(v) => {
            if let Some(conn) = v.get("conn").and_then(Value::as_str)
                && let Some(tx) = direct_senders.get(conn)
            {
                let _ = tx.send_json_value(v);
                return None;
            }
            Some(Outbound::Text(v))
        }
        Outbound::SerializedText { conn, wire } => {
            if let Some(tx) = direct_senders.get(&conn) {
                let _ = tx.send(PriorityClass::P1Interactive, Message::Text(wire.into()));
                return None;
            }
            Some(Outbound::SerializedText { conn, wire })
        }
        Outbound::Binary(bytes) => {
            if let Some(id) = bytes.get(..16)
                && let Some(tx) = direct_senders.get(&hex::encode(id))
            {
                let _ = tx.send_binary(PriorityClass::P1Interactive, bytes);
                return None;
            }
            Some(Outbound::Binary(bytes))
        }
    }
}

fn drain_direct_only(
    room: &mut Room,
    st: &State,
    direct_senders: &mut HashMap<String, DirectPeerSender>,
    conn_sources: Option<&mut HashMap<String, InboundSource>>,
    pool: &Arc<PeerPool>,
) {
    for msg in room.out.drain(..) {
        let _ = try_route_direct_outbound(msg, direct_senders);
    }
    sync_room_direct_state(room, st, direct_senders, conn_sources, pool);
}

/// Trailing-edge coalescing window for outbound change notifications.
const EVENT_COALESCE_WINDOW: Duration = Duration::from_millis(350);

#[derive(Default)]
struct EventCoalescer {
    window_until: Option<Instant>,
    pending: BTreeSet<String>,
}

impl EventCoalescer {
    fn push(&mut self, topic: &str, now: Instant) -> Option<String> {
        if topic == "remote" || topic.starts_with("peer:") {
            return None;
        }
        if self.pending.is_empty() && self.window_until.is_none_or(|until| now >= until) {
            self.window_until = Some(now + EVENT_COALESCE_WINDOW);
            return Some(topic.to_owned());
        }
        if !self.pending.contains("*") {
            if topic == "*" {
                self.pending.clear();
                self.pending.insert("*".into());
            } else {
                self.pending.insert(topic.to_owned());
            }
        }
        None
    }

    fn deadline(&self) -> Option<Instant> {
        (!self.pending.is_empty()).then_some(self.window_until?)
    }

    fn flush(&mut self, now: Instant) -> Vec<String> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        self.window_until = Some(now + EVENT_COALESCE_WINDOW);
        std::mem::take(&mut self.pending).into_iter().collect()
    }
}

type Reply = (String, [u8; 32], Value, Result<remote_storage::Response>);

struct RpcLimits {
    requests: Arc<Semaphore>,
    controls: Arc<Semaphore>,
}

fn dispatch(
    rpc: Rpc,
    room: &mut Room,
    st: &Arc<State>,
    limits: &RpcLimits,
    replies: &mpsc::Sender<Reply>,
) -> Result<()> {
    let control = rpc.route == crate::auth::CANCEL_ROUTE
        || rpc.route == crate::repo::predict::CANCEL_ROUTE
        || (rpc.route == "/coordinator"
            && matches!(
                rpc.body["action"].as_str(),
                Some("stop" | "stop-analysis" | "stop-candidate" | "stop-task" | "pause")
            ));
    let pool = if control {
        &limits.controls
    } else {
        &limits.requests
    };
    let Ok(permit) = pool.clone().try_acquire_owned() else {
        return room.reply(
            st,
            &rpc.conn,
            rpc.transcript,
            rpc.id,
            Err(anyhow::anyhow!("请求过多")),
        );
    };
    let st = st.clone();
    let tx = replies.clone();
    let binary = room.peer_binary(&rpc.conn);
    tokio::spawn(async move {
        let conn = rpc.conn;
        let transcript = rpc.transcript;
        let id = rpc.id;
        let work_conn = conn.clone();
        // Release both the blocking thread and semaphore permit before awaiting reply delivery
        // so outbound backpressure cannot pin either resource.
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let device = Device {
                id: &rpc.device,
                public_key: &rpc.key,
            };
            if let Some(payload) = rpc.binary_payload {
                remote_storage::request_binary_upload(&st, &device, &rpc.route, &rpc.body, payload)
            } else {
                remote_storage::request_response_with_conn(
                    &st,
                    &device,
                    &rpc.route,
                    rpc.body,
                    binary,
                    Some(&work_conn),
                )
            }
        })
        .await
        .unwrap_or_else(|e| Err(anyhow!("网关阻塞任务异常退出: {e}")));
        let _ = tx.send((conn, transcript, id, result)).await;
    });
    Ok(())
}

#[cfg(test)]
mod tests;
