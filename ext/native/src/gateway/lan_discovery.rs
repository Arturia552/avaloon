use super::crypto::{decode, valid_id, validate_direct_ws_url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    net::UdpSocket,
    sync::{Notify, broadcast},
    task::JoinHandle,
    time,
};

const DISCOVERY_MAGIC: &str = "avalonz-lan-v1";
pub(crate) const DEFAULT_DISCOVERY_PORT: u16 = 41820;
const BEACON_INTERVAL: Duration = Duration::from_secs(8);
const PEER_TTL: Duration = Duration::from_secs(45);
const MAX_DISCOVERED_PEERS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LanDiscoveredPeer {
    pub pc_id: String,
    pub name: String,
    pub endpoint: String,
    pub pk_fingerprint: String,
}

#[derive(Debug, Clone)]
pub(crate) struct BeaconIdentity {
    pub pc_id: String,
    pub name: String,
    pub ws_port: u16,
    pub pk_fingerprint: String,
    pub endpoint_hint: Option<String>,
}

struct DiscoveredRecord {
    peer: LanDiscoveredPeer,
    seen_at: Instant,
}

pub(crate) struct LanDiscovery {
    identity: Arc<Mutex<BeaconIdentity>>,
    records: Arc<Mutex<HashMap<String, DiscoveredRecord>>>,
    probe_notify: Arc<Notify>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for LanDiscovery {
    fn drop(&mut self) {
        if let Some(task) = self.task.get_mut().expect("lan task lock poisoned").take() {
            task.abort();
        }
    }
}

impl LanDiscovery {
    /// Starts UDP LAN beacon/probe service. Non-fatal if UDP bind fails in restricted sandboxes.
    pub(super) async fn start(
        &self,
        name: &str,
        port: u16,
        endpoint_hint: Option<String>,
        events: broadcast::Sender<String>,
    ) {
        {
            let mut id = self.identity.lock().expect("lan identity lock poisoned");
            id.name = name.to_owned();
            id.ws_port = port;
            id.endpoint_hint = endpoint_hint;
        }
        if self.running() {
            self.probe_now();
            return;
        }
        let default_bind = SocketAddr::from((Ipv4Addr::UNSPECIFIED, DEFAULT_DISCOVERY_PORT));
        let fallback_bind = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        let socket = match UdpSocket::bind(default_bind).await {
            Ok(sock) => Some(sock),
            Err(_) => UdpSocket::bind(fallback_bind).await.ok(),
        };
        let Some(socket) = socket else {
            log::debug!("UDP 局域网发现不可用，已降级为手动/中继连接");
            return;
        };
        let _ = socket.set_broadcast(true);
        let targets = vec![
            SocketAddr::from((Ipv4Addr::BROADCAST, DEFAULT_DISCOVERY_PORT)),
            SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_DISCOVERY_PORT)),
        ];
        let task = tokio::spawn(run_udp_loop(
            socket,
            targets,
            self.identity.clone(),
            self.records.clone(),
            self.probe_notify.clone(),
            events,
        ));
        *self.task.lock().expect("lan task lock poisoned") = Some(task);
    }

    pub(crate) fn disabled(identity: BeaconIdentity) -> Self {
        Self {
            identity: Arc::new(Mutex::new(identity)),
            records: Arc::new(Mutex::new(HashMap::new())),
            probe_notify: Arc::new(Notify::new()),
            task: Mutex::new(None),
        }
    }

    pub(super) fn running(&self) -> bool {
        self.task
            .lock()
            .expect("lan task lock poisoned")
            .as_ref()
            .is_some_and(|task| !task.is_finished())
    }

    pub(super) async fn stop(&self) {
        let task = self.task.lock().expect("lan task lock poisoned").take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        self.records
            .lock()
            .expect("lan records lock poisoned")
            .clear();
    }

    pub(crate) fn probe_now(&self) {
        self.probe_notify.notify_one();
    }

    pub(crate) fn peers(&self) -> Vec<LanDiscoveredPeer> {
        let now = Instant::now();
        let mut guard = self.records.lock().expect("lan records lock poisoned");
        guard.retain(|_, rec| now.saturating_duration_since(rec.seen_at) < PEER_TTL);
        let mut out: Vec<LanDiscoveredPeer> = guard.values().map(|r| r.peer.clone()).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.pc_id.cmp(&b.pc_id)));
        out
    }

    pub(crate) fn endpoint_for(&self, pc_id: &str, host_public_key: &str) -> Option<String> {
        let fp = host_public_key.get(..16)?;
        let now = Instant::now();
        let guard = self.records.lock().expect("lan records lock poisoned");
        let rec = guard.get(pc_id)?;
        if now.saturating_duration_since(rec.seen_at) >= PEER_TTL {
            return None;
        }
        (rec.peer.pk_fingerprint == fp).then(|| rec.peer.endpoint.clone())
    }
}

fn encode_beacon(id: &BeaconIdentity) -> Vec<u8> {
    let val = json!({
        "magic": DISCOVERY_MAGIC,
        "kind": "beacon",
        "pcId": id.pc_id,
        "name": id.name,
        "port": id.ws_port,
        "endpoint": id.endpoint_hint,
        "pkFingerprint": id.pk_fingerprint,
    });
    serde_json::to_vec(&val).expect("static discovery JSON")
}

fn encode_probe(pc_id: &str) -> Vec<u8> {
    let val = json!({
        "magic": DISCOVERY_MAGIC,
        "kind": "probe",
        "pcId": pc_id,
    });
    serde_json::to_vec(&val).expect("static discovery JSON")
}

fn accept_beacon(
    self_pc: &str,
    src_addr: SocketAddr,
    msg: &Value,
    records: &Mutex<HashMap<String, DiscoveredRecord>>,
    events: &broadcast::Sender<String>,
) {
    let Some(pc_id) = msg["pcId"]
        .as_str()
        .filter(|id| valid_id(id) && *id != self_pc)
    else {
        return;
    };
    let Some(name) = msg["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
    else {
        return;
    };
    let Some(port) = msg["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
    else {
        return;
    };
    let Some(fp) = msg["pkFingerprint"]
        .as_str()
        .filter(|s| decode::<8>(s).is_ok())
    else {
        return;
    };

    let endpoint = match src_addr.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() => {
            let candidate = format!("ws://{v4}:{port}/ws");
            if validate_direct_ws_url(&candidate).is_err() {
                return;
            }
            candidate
        }
        _ => match msg["endpoint"].as_str() {
            Some(ep) if validate_direct_ws_url(ep).is_ok() => ep.to_owned(),
            _ => return,
        },
    };

    let mut guard = records.lock().expect("lan records lock poisoned");
    if guard.len() >= MAX_DISCOVERED_PEERS && !guard.contains_key(pc_id) {
        let now = Instant::now();
        guard.retain(|_, rec| now.saturating_duration_since(rec.seen_at) < PEER_TTL);
        if guard.len() >= MAX_DISCOVERED_PEERS {
            return;
        }
    }
    let peer = LanDiscoveredPeer {
        pc_id: pc_id.to_owned(),
        name: name.to_owned(),
        endpoint,
        pk_fingerprint: fp.to_owned(),
    };
    if let Some(record) = guard.get_mut(pc_id)
        && record.peer == peer
    {
        record.seen_at = Instant::now();
        return;
    }
    guard.insert(
        pc_id.to_owned(),
        DiscoveredRecord {
            peer,
            seen_at: Instant::now(),
        },
    );
    let _ = events.send("remote".into());
}

async fn broadcast_packets(
    socket: &UdpSocket,
    targets: &[SocketAddr],
    identity: &Mutex<BeaconIdentity>,
) {
    let (probe, beacon) = {
        let id = identity.lock().expect("lan identity lock poisoned");
        if id.ws_port == 0 {
            return;
        }
        (encode_probe(&id.pc_id), encode_beacon(&id))
    };
    for &target in targets {
        let _ = socket.send_to(&beacon, target).await;
        let _ = socket.send_to(&probe, target).await;
    }
}

async fn run_udp_loop(
    socket: UdpSocket,
    targets: Vec<SocketAddr>,
    identity: Arc<Mutex<BeaconIdentity>>,
    records: Arc<Mutex<HashMap<String, DiscoveredRecord>>>,
    probe_notify: Arc<Notify>,
    events: broadcast::Sender<String>,
) {
    let mut buf = [0u8; 2048];
    let mut tick = time::interval(BEACON_INTERVAL);
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = probe_notify.notified() => {
                broadcast_packets(&socket, &targets, &identity).await;
            }
            _ = tick.tick() => {
                broadcast_packets(&socket, &targets, &identity).await;
                let mut records = records.lock().expect("lan records lock poisoned");
                let count = records.len();
                records.retain(|_, rec| rec.seen_at.elapsed() < PEER_TTL);
                if count != records.len() {
                    let _ = events.send("remote".into());
                }
            }
            recv = socket.recv_from(&mut buf) => {
                let Ok((len, src)) = recv else {
                    break;
                };
                if len == 0 || len > 1536 {
                    continue;
                }
                let Ok(val) = serde_json::from_slice::<Value>(&buf[..len]) else {
                    continue;
                };
                if val["magic"] != DISCOVERY_MAGIC {
                    continue;
                }
                match val["kind"].as_str() {
                    Some("probe") => {
                        let requester = val["pcId"].as_str().unwrap_or("");
                        let maybe_beacon = {
                            let id = identity.lock().expect("lan identity lock poisoned");
                            (requester != id.pc_id && id.ws_port > 0).then(|| encode_beacon(&id))
                        };
                        if let Some(beacon) = maybe_beacon {
                            let _ = socket.send_to(&beacon, src).await;
                        }
                    }
                    Some("beacon") => {
                        let self_pc = identity
                            .lock()
                            .expect("lan identity lock poisoned")
                            .pc_id
                            .clone();
                        accept_beacon(&self_pc, src, &val, &records, &events);
                    }
                    _ => {}
                }
            }
        }
    }
}
