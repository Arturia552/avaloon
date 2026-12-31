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
use config::{Config, IngressTickets};
use direct::{DirectInbound, DirectPeerSender, DirectWsHost};
use lan_discovery::{BeaconIdentity, LanDiscovery};
use pool::{LocalPeerIdentity, PeerLinkMode, PeerPool};
use power::PowerGuard;
use room::{BidirLifecycleEvent, Outbound, PreparedPair, RepoNotice, ReverseCall, Room, Rpc};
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
        let bind = direct_bind_override();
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
    pool: Option<&Arc<PeerPool>>,
    st: &State,
    cfg: &Config,
    root: String,
    requirement: String,
    status: &'static str,
    excerpt: Option<String>,
) {
    let has_outbound = pool.is_some_and(|p| p.has_online_outbound_peers());
    if !room.has_active_peers() && !has_outbound {
        return;
    }
    let goal = session_goal(st, &requirement);
    let title = format_notice_title(&root, goal.as_deref());
    let body = format_notice_body(status, excerpt.as_deref());
    let notice = RepoNotice {
        root,
        req: requirement,
        title,
        body,
    };
    if room.has_active_peers() {
        room.notice(st, &cfg.pc, notice.clone());
    }
    if has_outbound
        && let Some(pool) = pool
    {
        let nid = format!("notice-{}", crate::state::now());
        pool.broadcast_notice(&nid, &cfg.pc, &notice);
    }
}

pub(crate) fn start(st: Arc<State>) {
    GLOBAL_GATEWAY.start(st);
}

pub(crate) fn shutdown() {
    GLOBAL_GATEWAY.shutdown();
}

fn direct_bind_override() -> Option<SocketAddr> {
    std::env::var("WORKBENCH_DIRECT_BIND")
        .ok()
        .and_then(|s| s.parse::<SocketAddr>().ok())
}

struct LanServices {
    bind_override: Option<SocketAddr>,
    enable_udp: bool,
    discovery: Arc<LanDiscovery>,
    tickets: IngressTickets,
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

        let desired_bind = self
            .bind_override
            .unwrap_or_else(|| SocketAddr::from((Ipv4Addr::UNSPECIFIED, cfg.direct_port)));
        let reuse = self.host.as_ref().is_some_and(|(host, _)| {
            let addr = host.local_addr();
            addr.ip() == desired_bind.ip()
                && (desired_bind.port() == 0 || addr.port() == desired_bind.port())
        });

        // Room resets on configure. Discard events queued by the previous connections.
        let (tx, rx) = mpsc::channel(64);
        let host = if reuse {
            let (mut host, _) = self.host.take().expect("checked host exists");
            host.restart(cfg, self.tickets.clone(), tx).await;
            host
        } else {
            if let Some((mut prev, _)) = self.host.take() {
                prev.stop().await;
            }
            match DirectWsHost::bind(desired_bind, cfg, self.tickets.clone(), tx.clone()).await {
                Ok(host) => host,
                Err(err) => {
                    let fallback = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
                    if desired_bind != fallback {
                        log::warn!(
                            "直连监听绑定 {desired_bind} 失败，已自动降级为随机端口 {fallback}: {err:#}"
                        );
                        match DirectWsHost::bind(fallback, cfg, self.tickets.clone(), tx).await {
                            Ok(host) => host,
                            Err(fb_err) => {
                                log::warn!("直连监听降级绑定失败: {fb_err:#}");
                                return;
                            }
                        }
                    } else {
                        log::warn!("直连监听绑定失败: {err:#}");
                        return;
                    }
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
    tickets: IngressTickets,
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
    fn new(
        state_dir: PathBuf,
        installer: CloudflaredInstaller,
        tickets: IngressTickets,
    ) -> Self {
        let pair_registry = TunnelPairRegistry::new();
        let supervisor = CloudflaredSupervisor::new();
        let supervisor_rx = supervisor.subscribe();
        let (install_done_tx, install_done_rx) = mpsc::channel(4);
        Self {
            state_dir,
            pair_registry,
            tickets,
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
        let same_port = self
            .ingress
            .as_ref()
            .is_some_and(|(host, _)| host.local_addr().port() == cfg.tunnel_port);
        if same_port {
            if let Some((mut host, _)) = self.ingress.take() {
                host.restart(cfg.pc.clone(), self.tickets.clone(), tx).await;
                self.ingress = Some((host, rx));
            }
        } else {
            self.stop_ingress().await;
            match TunnelIngressHost::bind(
                cfg.tunnel_port,
                cfg.pc.clone(),
                self.tickets.clone(),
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
    direct_bind: Option<SocketAddr>,
    enable_udp_lan: bool,
) -> Result<GatewayInstance> {
    let installer = CloudflaredInstaller::new(st.dir.clone());
    launch_instance_with_tunnel(st, direct_bind, enable_udp_lan, installer)
}

fn launch_instance_with_tunnel(
    st: Arc<State>,
    direct_bind: Option<SocketAddr>,
    enable_udp_lan: bool,
    installer: CloudflaredInstaller,
) -> Result<GatewayInstance> {
    let cfg = Config::load(&st)?;
    let tickets = IngressTickets::load(&st, &cfg)?;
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
            bind_override: direct_bind,
            enable_udp: enable_udp_lan,
            discovery: Arc::new(LanDiscovery::disabled(beacon_id)),
            tickets: tickets.clone(),
            host: None,
        };
        lan.configure(&cfg, &st).await;
        let mut tunnel = TunnelServices::new(st.dir.clone(), installer, tickets.clone());
        tunnel.configure(&cfg).await;
        let local_id = LocalPeerIdentity::from_config(&cfg, lan.endpoints());
        let limits = RpcLimits::new();
        let idempotency = RpcIdempotencyCache::new();
        let pool_st = st.clone();
        let pool_rt = handle.clone();
        let pool_lan = lan.discovery.clone();
        let pool_tickets = tickets.clone();
        let pool_limits = limits.clone();
        let pool_idempotency = idempotency.clone();
        let pool = match tokio::task::spawn_blocking(move || {
            PeerPool::new(
                pool_st,
                pool_rt,
                local_id,
                pool_lan,
                pool_tickets,
                pool_limits,
                pool_idempotency,
            )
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
        run_gateway(st, cfg, rx, lan, tunnel, pool, tickets, limits, idempotency).await;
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
    conn_sources: Option<&HashMap<String, InboundSource>>,
    reverse_tx: Option<&mpsc::Sender<ReverseCall>>,
    pair_tx: Option<&mpsc::Sender<PairCompletion>>,
    power: &PowerGuard,
    idempotency: &RpcIdempotencyCache,
) -> CommandOutcome {
    match cmd {
        Command::Shutdown { reply } => CommandOutcome::Shutdown(reply),
        Command::Notice {
            root,
            requirement,
            status,
            excerpt,
        } => {
            handle_notice(room, pool, st, cfg, root, requirement, status, excerpt);
            CommandOutcome::Continue
        }
        Command::Route { route, body, reply } => {
            if let Some(tunnel) = tunnel.as_deref() {
                sync_tunnel_online(room, tunnel);
            }
            if route == "/remote/pair"
                && let Some(pair_tx) = pair_tx
            {
                let (token, ticket, url) = match room.prepare_pair_url(cfg) {
                    Ok(triple) => triple,
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        return CommandOutcome::Continue;
                    }
                };
                let pair_tx = pair_tx.clone();
                tokio::spawn(async move {
                    let prepared = tokio::task::spawn_blocking(move || {
                        let qr = room::encode_pair_qr(&url)?;
                        Ok(PreparedPair {
                            token,
                            ticket,
                            url,
                            qr,
                        })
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
            let res = exec_local_route(
                &route,
                &body,
                None,
                room,
                st,
                cfg,
                lan,
                tunnel,
                pool,
                conn_sources,
                reverse_tx,
                power,
                idempotency,
            )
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
    conn_sources: Option<&HashMap<String, InboundSource>>,
    reverse_tx: Option<&mpsc::Sender<ReverseCall>>,
    power: &PowerGuard,
    idempotency: &RpcIdempotencyCache,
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
                conn_sources,
                reverse_tx,
                power,
                idempotency,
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
    conn_sources: Option<&HashMap<String, InboundSource>>,
    reverse_tx: Option<&mpsc::Sender<ReverseCall>>,
    power: &PowerGuard,
    idempotency: &RpcIdempotencyCache,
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
        let (token, ticket, url) = room.prepare_pair_url(cfg)?;
        let qr = tokio::task::spawn_blocking(move || {
            let qr = room::encode_pair_qr(&url)?;
            Ok::<PreparedPair, anyhow::Error>(PreparedPair {
                token,
                ticket,
                url,
                qr,
            })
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
    if route == "/remote/revoke"
        && status.is_ok()
        && let Some(dev_id) = body.get("deviceId").and_then(Value::as_str)
    {
        idempotency.invalidate_device(dev_id);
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
    if let (Some(pool), Some(reverse_tx)) = (pool, reverse_tx) {
        sync_room_bidir_events(room, conn_sources, pool, reverse_tx);
    }
    if room.mutual_peer_updated {
        room.mutual_peer_updated = false;
        if let Some(pool) = pool {
            pool.sync_workers_async().await;
            pool.refresh_all_workers();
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

#[allow(clippy::too_many_arguments)]
async fn run_gateway(
    st: Arc<State>,
    mut cfg: Config,
    mut commands: mpsc::Receiver<Command>,
    mut lan: LanServices,
    mut tunnel: TunnelServices,
    pool: Arc<PeerPool>,
    tickets: IngressTickets,
    limits: RpcLimits,
    idempotency: RpcIdempotencyCache,
) {
    let power = PowerGuard::new();
    if let Err(e) = power.set(cfg.enabled && cfg.prevent_sleep) {
        log::warn!("恢复防睡眠设置失败: {e}");
    }
    let mut room = Room::with_services(tunnel.pair_registry(), tickets);
    room.enable_offload();
    room.set_direct_endpoints(lan.endpoints());
    room.online = tunnel.is_online();
    let mut direct_senders: HashMap<String, DirectPeerSender> = HashMap::new();
    let mut conn_sources: HashMap<String, InboundSource> = HashMap::new();
    let (replies, mut completed) = mpsc::channel::<Reply>(32);
    let (reverse_tx, mut reverse_rx) = mpsc::channel::<ReverseCall>(64);
    let (pair_tx, mut pair_rx) = mpsc::channel::<PairCompletion>(16);
    let mut feed = st.events.subscribe();
    let mut terminal_feed = st.terminal_events.subscribe();
    let mut stream_feed = st.stream_events.subscribe();
    let mut coalescer = EventCoalescer::default();
    let mut last_active_jobs = st.active();
    let mut tick = time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    let shutdown_reply = loop {
        room.reconnect = false;
        for rpc in room.pump_all_peers(&st, false) {
            let _ = dispatch(rpc, &mut room, &st, &limits, &idempotency, &replies);
        }
        drain_direct_only(
            &mut room,
            &st,
            &mut direct_senders,
            Some(&mut conn_sources),
            &pool,
            &reverse_tx,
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
                    Some(&conn_sources),
                    Some(&reverse_tx),
                    Some(&pair_tx),
                    &power,
                    &idempotency,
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
                    Some(&conn_sources),
                    Some(&reverse_tx),
                    &power,
                    &idempotency,
                )
                .await;
            }
            Some(call) = reverse_rx.recv() => {
                room.send_reverse_call(&st, call);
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
                let cur_active = st.active();
                if cur_active != last_active_jobs {
                    last_active_jobs = cur_active;
                    room.sync_active_jobs(&st, cur_active);
                }
            }
            Some(done) = room.recv_offload(), if has_offload => {
                for rpc in room.finish_offload(&st, done, false) {
                    let _ = dispatch(rpc, &mut room, &st, &limits, &idempotency, &replies);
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
                    &idempotency,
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
                    &idempotency,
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
                let cur_active = st.active();
                if cur_active != last_active_jobs {
                    last_active_jobs = cur_active;
                    room.sync_active_jobs(&st, cur_active);
                }
            }
            event = feed.recv() => match event {
                Ok(topic) => {
                    if let Some(immediate) = coalescer.push(&topic, Instant::now()) {
                        let _ = room.event(&st, &immediate);
                        let cur_active = st.active();
                        if cur_active != last_active_jobs {
                            last_active_jobs = cur_active;
                            room.sync_active_jobs(&st, cur_active);
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let Some(immediate) = coalescer.push("*", Instant::now()) {
                        let _ = room.event(&st, &immediate);
                        let cur_active = st.active();
                        if cur_active != last_active_jobs {
                            last_active_jobs = cur_active;
                            room.sync_active_jobs(&st, cur_active);
                        }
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
    idempotency: &RpcIdempotencyCache,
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
                let _ = dispatch(rpc, room, st, limits, idempotency, replies);
            }
        }
        DirectInbound::Binary { bytes } => {
            if bytes.get(..16).is_some_and(|id| {
                let conn = hex::encode(id);
                conn_sources.get(&conn) == Some(&source) && direct_senders.contains_key(&conn)
            }) && let Ok(Some(rpc)) = room.incoming_binary(st, cfg, bytes)
            {
                let _ = dispatch(rpc, room, st, limits, idempotency, replies);
            }
        }
    }
}

fn sync_room_bidir_events(
    room: &mut Room,
    conn_sources: Option<&HashMap<String, InboundSource>>,
    pool: &Arc<PeerPool>,
    reverse_tx: &mpsc::Sender<ReverseCall>,
) {
    for evt in room.drain_bidir_events() {
        match evt {
            BidirLifecycleEvent::Activated {
                peer_id,
                conn,
                transcript,
                active_jobs,
            } => {
                let link_mode = match conn_sources.and_then(|sources| sources.get(&conn)) {
                    Some(InboundSource::Lan) => PeerLinkMode::Direct,
                    Some(InboundSource::Tunnel) | None => PeerLinkMode::Relay,
                };
                pool.register_inbound_bidir(
                    peer_id,
                    conn,
                    transcript,
                    link_mode,
                    active_jobs,
                    reverse_tx.clone(),
                );
            }
            BidirLifecycleEvent::Deactivated { peer_id, conn } => {
                pool.unregister_inbound_bidir(&peer_id, &conn);
            }
            BidirLifecycleEvent::ActiveJobsUpdated {
                peer_id,
                conn,
                active_jobs,
            } => {
                pool.update_inbound_active_jobs(&peer_id, &conn, active_jobs);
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
    reverse_tx: &mpsc::Sender<ReverseCall>,
) {
    sync_room_bidir_events(room, conn_sources.as_deref(), pool, reverse_tx);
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
    sync_room_bidir_events(room, conn_sources.as_deref(), pool, reverse_tx);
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
    reverse_tx: &mpsc::Sender<ReverseCall>,
) {
    for msg in room.out.drain(..) {
        let _ = try_route_direct_outbound(msg, direct_senders);
    }
    sync_room_direct_state(room, st, direct_senders, conn_sources, pool, reverse_tx);
}

/// Trailing-edge coalescing window for outbound change notifications.
const EVENT_COALESCE_WINDOW: Duration = Duration::from_millis(350);

#[derive(Default)]
pub(super) struct EventCoalescer {
    window_until: Option<Instant>,
    pending: BTreeSet<String>,
}

impl EventCoalescer {
    pub(super) fn push(&mut self, topic: &str, now: Instant) -> Option<String> {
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

    pub(super) fn deadline(&self) -> Option<Instant> {
        (!self.pending.is_empty()).then_some(self.window_until?)
    }

    pub(super) fn flush(&mut self, now: Instant) -> Vec<String> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        self.window_until = Some(now + EVENT_COALESCE_WINDOW);
        std::mem::take(&mut self.pending).into_iter().collect()
    }
}

type Reply = (String, [u8; 32], Value, Result<remote_storage::Response>);

const RPC_IDEMPOTENCY_TTL: Duration = Duration::from_secs(300);
const RPC_IDEMPOTENCY_MAX_ENTRIES: usize = 512;
const RPC_IDEMPOTENCY_MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

type RpcIdempotencyKey = (String, String);
type RpcWaiter = oneshot::Sender<std::result::Result<remote_storage::Response, String>>;

#[derive(Clone)]
pub(crate) enum CachedRpcOutcome {
    Json(Value),
    Binary(Vec<u8>),
    Err(String),
}

impl CachedRpcOutcome {
    pub(crate) fn to_response(&self) -> Result<remote_storage::Response> {
        match self {
            Self::Json(v) => Ok(remote_storage::Response::Json(v.clone())),
            Self::Binary(b) => Ok(remote_storage::Response::Binary(b.clone())),
            Self::Err(msg) => Err(anyhow!("{msg}")),
        }
    }

    fn from_result(res: &Result<remote_storage::Response>) -> Self {
        match res {
            Ok(remote_storage::Response::Json(v)) => Self::Json(v.clone()),
            Ok(remote_storage::Response::Binary(b)) => Self::Binary(b.clone()),
            Err(e) => Self::Err(e.to_string()),
        }
    }
}

fn clone_rpc_result_for_waiter(
    res: &Result<remote_storage::Response>,
) -> std::result::Result<remote_storage::Response, String> {
    match res {
        Ok(remote_storage::Response::Json(v)) => Ok(remote_storage::Response::Json(v.clone())),
        Ok(remote_storage::Response::Binary(b)) => Ok(remote_storage::Response::Binary(b.clone())),
        Err(e) => Err(e.to_string()),
    }
}

fn json_exceeds_bytes(value: &Value, limit: usize) -> bool {
    let mut stack = vec![value];
    let mut total = 0usize;
    while let Some(cur) = stack.pop() {
        match cur {
            Value::Null => total = total.saturating_add(4),
            Value::Bool(true) => total = total.saturating_add(4),
            Value::Bool(false) => total = total.saturating_add(5),
            Value::Number(_) => total = total.saturating_add(16),
            Value::String(s) => total = total.saturating_add(s.len()).saturating_add(2),
            Value::Array(arr) => {
                total = total.saturating_add(2).saturating_add(arr.len());
                for item in arr {
                    stack.push(item);
                }
            }
            Value::Object(map) => {
                total = total.saturating_add(2).saturating_add(map.len() * 4);
                for (k, v) in map {
                    total = total.saturating_add(k.len());
                    stack.push(v);
                }
            }
        }
        if total > limit {
            return true;
        }
    }
    false
}

fn response_exceeds_cache_limit(res: &Result<remote_storage::Response>) -> bool {
    match res {
        Ok(remote_storage::Response::Binary(b)) => b.len() > RPC_IDEMPOTENCY_MAX_BODY_BYTES,
        Ok(remote_storage::Response::Json(v)) => {
            json_exceeds_bytes(v, RPC_IDEMPOTENCY_MAX_BODY_BYTES)
        }
        Err(e) => e.to_string().len() > RPC_IDEMPOTENCY_MAX_BODY_BYTES,
    }
}

fn rpc_idempotency_key(device_id: &str, rpc_id: &Value) -> Option<RpcIdempotencyKey> {
    if device_id.is_empty() {
        return None;
    }
    let id_str = match rpc_id {
        Value::String(s) if !s.is_empty() => s.clone(),
        Value::Number(n) => n
            .as_u64()
            .map(|v| v.to_string())
            .or_else(|| n.as_i64().map(|v| v.to_string()))?,
        _ => return None,
    };
    Some((device_id.to_owned(), id_str))
}

enum IdempotencyEntry {
    InFlight {
        seq: u64,
        waiters: Vec<RpcWaiter>,
    },
    Completed {
        seq: u64,
        expires_at: Instant,
        response: CachedRpcOutcome,
    },
}

#[derive(Default)]
struct RpcIdempotencyState {
    next_seq: u64,
    entries: HashMap<RpcIdempotencyKey, IdempotencyEntry>,
}

impl RpcIdempotencyState {
    fn purge_expired(&mut self, now: Instant) {
        self.entries.retain(|_, entry| match entry {
            IdempotencyEntry::InFlight { .. } => true,
            IdempotencyEntry::Completed { expires_at, .. } => *expires_at > now,
        });
    }

    fn enforce_limit(&mut self) {
        while self.entries.len() > RPC_IDEMPOTENCY_MAX_ENTRIES {
            let oldest_completed = self
                .entries
                .iter()
                .filter_map(|(k, entry)| match entry {
                    IdempotencyEntry::Completed { seq, .. } => Some((k.clone(), *seq)),
                    IdempotencyEntry::InFlight { .. } => None,
                })
                .min_by_key(|(_, seq)| *seq);
            let Some((key, _)) = oldest_completed else {
                break;
            };
            self.entries.remove(&key);
        }
    }
}

pub(crate) enum IdempotencyDecision {
    Bypass,
    Hit(CachedRpcOutcome),
    Wait(oneshot::Receiver<std::result::Result<remote_storage::Response, String>>),
    Execute(RpcIdempotencyGuard),
}

pub(crate) struct RpcIdempotencyGuard {
    cache: RpcIdempotencyCache,
    key: Option<RpcIdempotencyKey>,
    seq: u64,
}

impl RpcIdempotencyGuard {
    pub(crate) fn complete(mut self, result: &Result<remote_storage::Response>) {
        let Some(key) = self.key.take() else {
            return;
        };
        let now = Instant::now();
        let cacheable = !response_exceeds_cache_limit(result);
        let waiters = {
            let mut state = self
                .cache
                .inner
                .lock()
                .expect("rpc idempotency cache lock poisoned");
            state.purge_expired(now);
            let matches_seq = matches!(
                state.entries.get(&key),
                Some(IdempotencyEntry::InFlight { seq, .. }) if *seq == self.seq
            );
            if !matches_seq {
                return;
            }
            let waiters = match state.entries.remove(&key) {
                Some(IdempotencyEntry::InFlight { waiters, .. }) => waiters,
                _ => Vec::new(),
            };
            if cacheable {
                state.entries.insert(
                    key,
                    IdempotencyEntry::Completed {
                        seq: self.seq,
                        expires_at: now + RPC_IDEMPOTENCY_TTL,
                        response: CachedRpcOutcome::from_result(result),
                    },
                );
                state.enforce_limit();
            }
            waiters
        };
        for waiter in waiters {
            let _ = waiter.send(clone_rpc_result_for_waiter(result));
        }
    }

    pub(crate) fn abort(mut self) {
        self.abort_inner();
    }

    fn abort_inner(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        let waiters = {
            let mut state = self
                .cache
                .inner
                .lock()
                .expect("rpc idempotency cache lock poisoned");
            let matches_seq = matches!(
                state.entries.get(&key),
                Some(IdempotencyEntry::InFlight { seq, .. }) if *seq == self.seq
            );
            if !matches_seq {
                return;
            }
            match state.entries.remove(&key) {
                Some(IdempotencyEntry::InFlight { waiters, .. }) => waiters,
                _ => Vec::new(),
            }
        };
        drop(waiters);
    }
}

impl Drop for RpcIdempotencyGuard {
    fn drop(&mut self) {
        self.abort_inner();
    }
}

#[derive(Clone, Default)]
pub(crate) struct RpcIdempotencyCache {
    inner: Arc<Mutex<RpcIdempotencyState>>,
}

impl RpcIdempotencyCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn begin(&self, device_id: &str, rpc_id: &Value) -> IdempotencyDecision {
        let Some(key) = rpc_idempotency_key(device_id, rpc_id) else {
            return IdempotencyDecision::Bypass;
        };
        let now = Instant::now();
        let mut state = self
            .inner
            .lock()
            .expect("rpc idempotency cache lock poisoned");
        state.purge_expired(now);
        if let Some(entry) = state.entries.get_mut(&key) {
            match entry {
                IdempotencyEntry::Completed { response, .. } => {
                    return IdempotencyDecision::Hit(response.clone());
                }
                IdempotencyEntry::InFlight { waiters, .. } => {
                    let (tx, rx) = oneshot::channel();
                    waiters.push(tx);
                    return IdempotencyDecision::Wait(rx);
                }
            }
        }
        state.next_seq = state.next_seq.wrapping_add(1);
        let seq = state.next_seq;
        state.entries.insert(
            key.clone(),
            IdempotencyEntry::InFlight {
                seq,
                waiters: Vec::new(),
            },
        );
        IdempotencyDecision::Execute(RpcIdempotencyGuard {
            cache: self.clone(),
            key: Some(key),
            seq,
        })
    }

    pub(crate) fn invalidate_device(&self, device_id: &str) {
        let mut state = self
            .inner
            .lock()
            .expect("rpc idempotency cache lock poisoned");
        state.entries.retain(|(dev, _), _| dev != device_id);
    }
}

#[derive(Clone)]
pub(crate) struct RpcLimits {
    pub(crate) requests: Arc<Semaphore>,
    pub(crate) controls: Arc<Semaphore>,
    pub(crate) handoff: Arc<Semaphore>,
}

impl RpcLimits {
    pub(crate) fn new() -> Self {
        Self {
            requests: Arc::new(Semaphore::new(32)),
            controls: Arc::new(Semaphore::new(8)),
            handoff: Arc::new(Semaphore::new(4)),
        }
    }

    pub(crate) fn is_control_route(route: &str, body: &Value) -> bool {
        route == crate::auth::CANCEL_ROUTE
            || route == crate::repo::predict::CANCEL_ROUTE
            || (route == "/coordinator"
                && matches!(
                    body["action"].as_str(),
                    Some("stop" | "stop-analysis" | "stop-candidate" | "stop-task" | "pause")
                ))
    }
}

pub(super) struct InboundRpcWork {
    pub(super) device: String,
    pub(super) key: String,
    pub(super) conn: String,
    pub(super) id: Value,
    pub(super) route: String,
    pub(super) body: Value,
    pub(super) binary_payload: Option<Vec<u8>>,
    pub(super) binary: bool,
}

pub(super) fn dispatch_inbound_rpc<F, Fut>(
    work: InboundRpcWork,
    st: &Arc<State>,
    limits: &RpcLimits,
    idempotency: &RpcIdempotencyCache,
    send_async: F,
) -> Option<(Value, Result<remote_storage::Response>)>
where
    F: FnOnce(Value, Result<remote_storage::Response>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let guard = match idempotency.begin(&work.device, &work.id) {
        IdempotencyDecision::Hit(cached) => {
            return Some((work.id, cached.to_response()));
        }
        IdempotencyDecision::Wait(rx) => {
            let id = work.id;
            tokio::spawn(async move {
                let result = match rx.await {
                    Ok(Ok(resp)) => Ok(resp),
                    Ok(Err(msg)) => Err(anyhow!("{msg}")),
                    Err(_) => Err(anyhow!("网关阻塞任务异常退出")),
                };
                send_async(id, result).await;
            });
            return None;
        }
        IdempotencyDecision::Execute(guard) => Some(guard),
        IdempotencyDecision::Bypass => None,
    };

    let is_async_handoff =
        work.binary_payload.is_none() && crate::handoff::is_async_handoff_route(&work.route);
    let pool = if is_async_handoff {
        &limits.handoff
    } else if RpcLimits::is_control_route(&work.route, &work.body) {
        &limits.controls
    } else {
        &limits.requests
    };
    let Ok(permit) = pool.clone().try_acquire_owned() else {
        if let Some(guard) = guard {
            guard.abort();
        }
        return Some((work.id, Err(anyhow!("请求过多"))));
    };
    let st = Arc::clone(st);
    if is_async_handoff {
        tokio::spawn(async move {
            let id = work.id;
            let device = Device {
                id: &work.device,
                public_key: &work.key,
            };
            let result =
                remote_storage::request_handoff_async(&st, &device, &work.route, work.body).await;
            drop(permit);
            if let Some(guard) = guard {
                guard.complete(&result);
            }
            send_async(id, result).await;
        });
    } else {
        tokio::spawn(async move {
            let id = work.id;
            let work_conn = work.conn;
            let binary = work.binary;
            // Release both the blocking thread and semaphore permit before awaiting reply delivery
            // so outbound backpressure cannot pin either resource.
            let result = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let device = Device {
                    id: &work.device,
                    public_key: &work.key,
                };
                if let Some(payload) = work.binary_payload {
                    remote_storage::request_binary_upload(
                        &st,
                        &device,
                        &work.route,
                        &work.body,
                        payload,
                    )
                } else {
                    remote_storage::request_response_with_conn(
                        &st,
                        &device,
                        &work.route,
                        work.body,
                        binary,
                        Some(&work_conn),
                    )
                }
            })
            .await
            .unwrap_or_else(|e| Err(anyhow!("网关阻塞任务异常退出: {e}")));
            if let Some(guard) = guard {
                guard.complete(&result);
            }
            send_async(id, result).await;
        });
    }
    None
}

fn dispatch(
    rpc: Rpc,
    room: &mut Room,
    st: &Arc<State>,
    limits: &RpcLimits,
    idempotency: &RpcIdempotencyCache,
    replies: &mpsc::Sender<Reply>,
) -> Result<()> {
    let conn = rpc.conn;
    let transcript = rpc.transcript;
    let binary = room.peer_binary(&conn);
    let tx = replies.clone();
    let conn_async = conn.clone();
    let immediate = dispatch_inbound_rpc(
        InboundRpcWork {
            device: rpc.device,
            key: rpc.key,
            conn: conn.clone(),
            id: rpc.id,
            route: rpc.route,
            body: rpc.body,
            binary_payload: rpc.binary_payload,
            binary,
        },
        st,
        limits,
        idempotency,
        move |id, result| async move {
            let _ = tx.send((conn_async, transcript, id, result)).await;
        },
    );
    if let Some((id, result)) = immediate {
        return room.reply(st, &conn, transcript, id, result);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
