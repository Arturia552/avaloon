use nsh_core::prelude::*;
use serde::Deserialize;
use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use workbench_protocol::{decode_lower_hex, valid_id};

const PORT: u16 = 41820;
const MAGIC: &str = "avalonz-lan-v1";
const MAX_PEERS: usize = 64;
const TTL: Duration = Duration::from_secs(45);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Beacon {
    magic: String,
    kind: String,
    pc_id: String,
    name: String,
    port: u16,
    pk_fingerprint: String,
}

#[derive(Clone, Default, JsObject)]
pub struct LanDiscoveredPeer {
    pub pc_id: String,
    pub name: String,
    pub endpoint: String,
    pub pk_fingerprint: String,
}

fn parse_beacon(bytes: &[u8], src: SocketAddr) -> Option<LanDiscoveredPeer> {
    let SocketAddr::V4(src) = src else { return None };
    let ip = src.ip();
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || ip.is_broadcast() {
        return None;
    }
    let msg: Beacon = serde_json::from_slice(bytes).ok()?;
    let name = msg.name.trim();
    if msg.magic != MAGIC
        || msg.kind != "beacon"
        || !valid_id(&msg.pc_id)
        || name.is_empty()
        || msg.name.len() > 512
        || name.chars().any(char::is_control)
        || msg.port == 0
        || decode_lower_hex::<8>(&msg.pk_fingerprint).is_err()
    {
        return None;
    }
    // The advertised endpoint may belong to a different network interface.
    Some(LanDiscoveredPeer {
        pc_id: msg.pc_id,
        name: name.to_owned(),
        endpoint: format!("ws://{ip}:{}/ws", msg.port),
        pk_fingerprint: msg.pk_fingerprint,
    })
}

type Records = HashMap<String, (LanDiscoveredPeer, Instant)>;
static RECORDS: LazyLock<Mutex<Records>> = LazyLock::new(Mutex::default);

pub(crate) fn discover() -> io::Result<Vec<LanDiscoveredPeer>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT))
        .or_else(|_| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)))?;
    socket.set_broadcast(true)?;
    let probe = serde_json::json!({"magic": MAGIC, "kind": "probe", "pcId": ""});
    socket.send_to(probe.to_string().as_bytes(), (Ipv4Addr::BROADCAST, PORT))?;
    let deadline = Instant::now() + Duration::from_millis(750);
    let mut buf = [0; 2048];
    let mut peers = Records::new();
    for _ in 0..256 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || peers.len() >= MAX_PEERS {
            break;
        }
        socket.set_read_timeout(Some(remaining))?;
        match socket.recv_from(&mut buf) {
            Ok((len, src)) if len <= 1536 => {
                if let Some(peer) = parse_beacon(&buf[..len], src) {
                    peers.insert(peer.pc_id.clone(), (peer, Instant::now()));
                }
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                break;
            }
            Err(e) => return Err(e),
        }
    }
    let mut records = RECORDS.lock().expect("LAN records lock poisoned");
    records.retain(|_, (_, seen)| seen.elapsed() < TTL);
    for (id, record) in peers {
        if records.get(&id).map_or(records.len() < MAX_PEERS, |old| old.1 < record.1) {
            records.insert(id, record);
        }
    }
    let mut result: Vec<_> = records.values().map(|(peer, _)| peer.clone()).collect();
    result.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.pc_id.cmp(&b.pc_id)));
    Ok(result)
}
