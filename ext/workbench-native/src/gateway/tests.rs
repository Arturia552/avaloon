use super::{config::Config, room::Room};
use crate::state::State;
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use workbench_protocol::{
    crypto::{ClientChannel, ClientHandshake},
    vector,
};

const OTHER: &str = "33333333333333333333333333333333";

fn start_client(
    pc: &str,
    conn: &str,
    invite: &str,
    pinned_host_pk: Option<&str>,
) -> ClientHandshake {
    ClientHandshake::start_with_entropy(
        vector::DEVICE_ID,
        vector::CLIENT_SEED,
        pc,
        conn,
        invite,
        pinned_host_pk,
        [4u8; 32],
        vector::SALT,
    )
    .expect("valid test client handshake")
}

struct Phone {
    transcript: [u8; 32],
    code: String,
    client_sig: String,
    channel: ClientChannel,
}

impl Phone {
    fn accept(handshake: ClientHandshake, ack: &Value) -> (Self, Value) {
        let est = handshake.accept_ack(ack).expect("valid host hello_ack");
        let open = est.open().clone();
        (
            Self {
                transcript: *est.transcript(),
                code: est.code().to_owned(),
                client_sig: est.client_sig().to_owned(),
                channel: est.into_channel(),
            },
            open,
        )
    }

    fn seal(&mut self, msg: &Value) -> String {
        self.channel.seal_json(msg).expect("seal client frame")
    }

    fn read(&mut self, frame: &Value) -> Value {
        self.channel
            .open_json(frame["data"].as_str().expect("frame data"))
            .expect("open host frame")
    }

    fn proof(&self) -> Value {
        json!({
            "kind": "client_proof",
            "sig": self.client_sig,
            "device_name": "phone",
        })
    }

    fn proof_with_caps(&self, caps: &[&str]) -> Value {
        json!({
            "kind": "client_proof",
            "sig": self.client_sig,
            "device_name": "phone",
            "caps": caps,
        })
    }
}

fn test_tunnel_token(account: &str, tunnel: &str, secret: &str) -> String {
    let payload = json!({
        "a": account,
        "t": tunnel,
        "s": secret,
    });
    workbench_protocol::base64_encode(payload.to_string().as_bytes())
}

struct Host {
    _dir: TempDir,
    st: Arc<State>,
    cfg: Config,
    room: Room,
}

impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let st = State::open(dir.path()).unwrap();
        let mut cfg = Config::load(&st).unwrap();
        cfg.enabled = true;
        cfg.tunnel_domain = "relay.example".into();
        cfg.set_tunnel_token(test_tunnel_token("acct-host", "tun-host", "sec-host"));
        let mut room = Room::default();
        room.online = true;
        Self {
            _dir: dir,
            st,
            cfg,
            room,
        }
    }

    fn host_pk(&self) -> String {
        hex::encode(self.cfg.identity.verifying_key().as_bytes())
    }

    fn local(&mut self, route: &str, body: Value) -> Result<Value> {
        self.room.local(&self.st, &mut self.cfg, route, &body, None)
    }

    fn status(&mut self) -> Value {
        self.local("/remote/status", json!({})).unwrap()
    }

    fn input(&mut self, msg: Value) -> Option<super::room::Rpc> {
        self.room.incoming(&self.st, &self.cfg, &msg).unwrap()
    }

    fn invite(&mut self) -> String {
        let status = self.local("/remote/pair", json!({})).unwrap();
        let short_code = status["invite"]["shortCode"]
            .as_str()
            .expect("tunnel invite shortCode immediately available");
        assert_eq!(short_code.len(), 6);
        let qr = status["invite"]["qr"].as_str().expect("invite qr");
        assert!(qr.starts_with("data:image/png;base64,"));
        let url = status["invite"]["url"].as_str().expect("invite url");
        let parsed = workbench_protocol::parse_pair_link(url).expect("valid pair link");
        assert_eq!(parsed.url, format!("wss://{}/ws", self.cfg.tunnel_domain));
        assert_eq!(parsed.tk, self.cfg.direct_only_ticket("client"));
        parsed.invite
    }

    fn join(&mut self, conn: &str, invite: &str) -> Phone {
        self.join_with_caps(conn, invite, None)
    }

    fn join_with_caps(&mut self, conn: &str, invite: &str, caps: Option<&[&str]>) -> Phone {
        self.input(json!({"kind":"peer_state","conn":conn,"online":true}));
        let pinned = invite.is_empty().then(|| self.host_pk());
        let handshake = start_client(&self.cfg.pc, conn, invite, pinned.as_deref());
        self.input(json!({"kind":"handshake","conn":conn,"data":handshake.hello()}));
        let ack = self.room.out.pop().unwrap().into_text();
        self.finish_join_with_caps(conn, handshake, &ack, caps)
    }

    fn finish_join(&mut self, conn: &str, handshake: ClientHandshake, ack: &Value) -> Phone {
        self.finish_join_with_caps(conn, handshake, ack, None)
    }

    fn finish_join_with_caps(
        &mut self,
        conn: &str,
        handshake: ClientHandshake,
        ack: &Value,
        caps: Option<&[&str]>,
    ) -> Phone {
        let (mut phone, open) = Phone::accept(handshake, &ack["data"]);
        self.input(json!({"kind":"handshake","conn":conn,"data":open}));
        let proof_msg = match caps {
            Some(list) => phone.proof_with_caps(list),
            None => phone.proof(),
        };
        let proof = phone.seal(&proof_msg);
        self.input(json!({"kind":"frame","conn":conn,"data":proof}));
        phone
    }

    fn add_session(&self, root: &str, requirement: &str, goal: &str) {
        self.st
            .read(|db| {
                db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [root])?;
                db.execute(
                    "INSERT INTO sessions(id,root,goal,branch,base) VALUES(?,?,?,'main','0000000')",
                    [requirement, root, goal],
                )?;
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn local_approval_binds_the_proven_key_and_revokes_all_sessions() {
    let mut h = Host::new();
    let invite = h.invite();
    let short_code = h.status()["invite"]["shortCode"]
        .as_str()
        .expect("shortCode registered")
        .to_owned();
    for conn in [vector::CONN, OTHER] {
        h.input(json!({"kind":"peer_state","conn":conn,"online":true}));
    }
    let first = start_client(&h.cfg.pc, vector::CONN, &invite, None);
    h.input(json!({"kind":"handshake","conn":vector::CONN,"data":first.hello()}));
    let ack = h.room.out.pop().unwrap().into_text();
    assert_eq!(ack["conn"], vector::CONN);
    assert!(h.room.out.is_empty());
    assert!(
        h.room
            .pair_registry()
            .redeem(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                &short_code,
            )
            .is_err(),
        "shortCode must be unregistered synchronously once pairing handshake consumes invite"
    );

    let second = ClientHandshake::start_with_entropy(
        "phone-2",
        &hex::encode([5u8; 32]),
        &h.cfg.pc,
        OTHER,
        &invite,
        None,
        [4u8; 32],
        vector::SALT,
    )
    .unwrap();
    h.input(json!({"kind":"handshake","conn":OTHER,"data":second.hello()}));
    assert!(h.room.out.is_empty());

    let mut phone = h.finish_join(vector::CONN, first, &ack);
    assert_eq!(
        phone.read(&h.room.out.pop().unwrap().into_text())["kind"],
        "pair_pending"
    );
    let status = h.status();
    assert!(status["devices"].as_array().unwrap().is_empty());
    assert!(status["invite"].is_null());
    assert_eq!(
        status["pending"]["transcript"],
        hex::encode(phone.transcript)
    );
    assert_eq!(status["pending"]["code"], phone.code);
    h.room.out.clear();
    h.room.event(&h.st, "attention").unwrap();
    assert!(h.room.out.is_empty());
    assert!(
        h.local("/remote/approve", json!({"transcript":"00".repeat(32)}))
            .is_err()
    );
    let decision = json!({"transcript":hex::encode(phone.transcript),"publicKey":"ignored"});
    let status = h.local("/remote/approve", decision.clone()).unwrap();
    assert_eq!(status["devices"].as_array().unwrap().len(), 1);
    assert_eq!(status["devices"][0]["id"], vector::DEVICE_ID);
    assert_eq!(status["onlineDevices"], json!([vector::DEVICE_ID]));
    assert_eq!(status["devices"][0]["publicKey"], vector::CLIENT_PK);
    assert!(h.local("/remote/approve", decision).is_err());
    let approved = h.room.out.pop().unwrap().into_text();
    assert_eq!(approved["conn"], vector::CONN);
    assert_eq!(phone.read(&approved)["kind"], "pair_ok");
    assert!(h.room.out.is_empty());
    h.room.event(&h.st, "attention").unwrap();
    assert_eq!(
        phone.read(&h.room.out.pop().unwrap().into_text()),
        json!({"kind":"event","topic":"attention"})
    );
    let rpc_data = phone.seal(&json!({"id":"1","route":"/projects","body":{}}));
    let rpc = h
        .input(json!({"kind":"frame","conn":vector::CONN,"data":rpc_data}))
        .unwrap();
    assert_eq!(rpc.key, vector::CLIENT_PK);
    let mut next = h.join(OTHER, "");
    assert_eq!(
        next.read(&h.room.out.pop().unwrap().into_text())["kind"],
        "auth_ok"
    );
    assert_ne!(next.transcript, phone.transcript);
    let status = h
        .local("/remote/revoke", json!({"deviceId":vector::DEVICE_ID}))
        .unwrap();
    assert!(status["onlineDevices"].as_array().unwrap().is_empty());
    assert!(status["devices"].as_array().unwrap().is_empty());
    assert!(h.room.reconnect);
    h.join(vector::CONN, "");
    assert!(h.room.out.is_empty());
}

#[test]
fn stale_and_remote_decisions_never_authorize() {
    for cause in [
        "reject",
        "expiry",
        "disconnect",
        "repeat",
        "rpc",
        "forgery",
        "chunk",
    ] {
        let mut h = Host::new();
        let invite = h.invite();
        let mut phone = h.join(vector::CONN, &invite);
        assert_eq!(
            phone.read(&h.room.out.pop().unwrap().into_text())["kind"],
            "pair_pending"
        );
        let decision = json!({"transcript":hex::encode(phone.transcript)});
        h.room.out.clear();
        match cause {
            "reject" => {
                h.local("/remote/reject", decision.clone()).unwrap();
                assert_eq!(
                    phone.read(&h.room.out.pop().unwrap().into_text())["reason"],
                    "rejected"
                );
            }
            "expiry" => {
                h.room
                    .expire(&h.st, Instant::now() + Duration::from_secs(301))
                    .unwrap();
                assert_eq!(
                    phone.read(&h.room.out.pop().unwrap().into_text())["reason"],
                    "expired"
                );
            }
            "disconnect" => {
                h.input(json!({"kind":"peer_state","conn":vector::CONN,"online":false}));
            }
            "repeat" => {
                let repeat = start_client(&h.cfg.pc, vector::CONN, &invite, None);
                h.input(json!({"kind":"handshake","conn":vector::CONN,"data":repeat.hello()}));
            }
            _ => {
                let payload = match cause {
                    "rpc" => json!({"id":"1","route":"/projects","body":{}}),
                    "forgery" => {
                        json!({"kind":"pair_ok","transcript":hex::encode(phone.transcript)})
                    }
                    _ => json!({"kind":"chunk"}),
                };
                let frame = phone.seal(&payload);
                assert!(
                    h.input(json!({"kind":"frame","conn":vector::CONN,"data":frame}))
                        .is_none()
                );
            }
        }
        assert!(h.local("/remote/approve", decision).is_err(), "{cause}");
        let status = h.status();
        assert!(
            status["pending"].is_null() && status["devices"].as_array().unwrap().is_empty(),
            "{cause}"
        );
    }
}

#[test]
fn pair_token_formats_and_signed_peer_introduction_tamper_resistance() -> Result<()> {
    use super::crypto::{
        PairToken, PeerIntroduction, sign_peer_introduction, verify_peer_introduction,
    };
    use workbench_protocol::{PairLink, SigningKey};

    // 1. PairToken round-trip across all 3 formats + /remote/status pairToken exposure.
    let mut link = PairLink::default();
    link.pc = "pc-host".into();
    link.url = "wss://relay.avalonz.dev/ws".into();
    link.tk = "11".repeat(32);
    link.invite = "22".repeat(16);
    let tok_link = PairToken::Link(link.clone());
    let formatted_link = tok_link.format()?;
    assert!(formatted_link.starts_with("workbench://pair?"));
    assert_eq!(PairToken::parse(&formatted_link)?, tok_link);

    let tok_short = PairToken::RelayShortCode {
        host: "relay.avalonz.dev:8443".into(),
        code: "AB23CD".into(),
    };
    assert_eq!(
        tok_short.format()?,
        "avalonz1:relay.avalonz.dev:8443#AB23CD"
    );
    assert_eq!(
        PairToken::parse("  avalonz1:relay.avalonz.dev:8443#ab23cd ")?,
        tok_short
    );

    let tok_lan = PairToken::DirectLan {
        endpoint: "ws://192.168.1.50:49152/ws".into(),
        pc: "pc-lan".into(),
        tk: "aa".repeat(32),
        invite: "bb".repeat(16),
    };
    let formatted_lan = tok_lan.format()?;
    assert!(formatted_lan.starts_with("avalonz1-lan://192.168.1.50:49152?"));
    assert_eq!(PairToken::parse(&formatted_lan)?, tok_lan);

    // Verify /remote/status pairToken in Relay shortCode mode and LAN-only mode.
    let mut relay_host = Host::new();
    let _ = relay_host.invite();
    let st_relay = relay_host.status();
    let relay_pt = st_relay["pairToken"].as_str().expect("relay pairToken");
    assert!(
        relay_pt.starts_with("avalonz1:relay.example#"),
        "got {relay_pt}"
    );
    assert_eq!(st_relay["invite"]["pairToken"], json!(relay_pt));

    let mut lan_host = Host::new();
    lan_host.cfg.tunnel_domain.clear();
    lan_host.room.online = false;
    lan_host
        .room
        .set_direct_endpoints(vec!["ws://127.0.0.1:45555/ws".into()]);
    lan_host.local("/remote/pair", json!({}))?;
    let st_lan = lan_host.status();
    let lan_pt = st_lan["pairToken"].as_str().expect("lan pairToken");
    assert!(
        lan_pt.starts_with("avalonz1-lan://127.0.0.1:45555?"),
        "got {lan_pt}"
    );

    // 2. Ed25519 PeerIntroduction signing & tamper rejection.
    let introducer_key = SigningKey::from_bytes(&[11u8; 32]);
    let introducer_pk = hex::encode(introducer_key.verifying_key().as_bytes());
    let wrong_key = SigningKey::from_bytes(&[22u8; 32]);
    let wrong_pk = hex::encode(wrong_key.verifying_key().as_bytes());
    let peer_key = SigningKey::from_bytes(&[33u8; 32]);
    let peer_pk = hex::encode(peer_key.verifying_key().as_bytes());

    let now_secs = (crate::state::now().max(0) as u64) / 1000;
    let mut intro = PeerIntroduction::default();
    intro.introducer_pc = "pc-a".into();
    intro.peer_pc = "pc-c".into();
    intro.peer_name = "Home Desktop".into();
    intro.peer_pk = peer_pk;
    intro.relay_url = "wss://relay.example/ws".into();
    intro.client_ticket = "cc".repeat(32);
    intro.direct_endpoints = vec!["ws://192.168.1.9:50000/ws".into()];
    intro.issued_at = now_secs;
    sign_peer_introduction(&introducer_key, &mut intro)?;
    verify_peer_introduction(&introducer_pk, &intro)?;
    assert!(verify_peer_introduction(&wrong_pk, &intro).is_err());

    // Freshness window enforcement: stale (>86400s) and far-future (>300s) signed cards are rejected!
    let mut stale_intro = intro.clone();
    stale_intro.issued_at = now_secs.saturating_sub(86_401);
    sign_peer_introduction(&introducer_key, &mut stale_intro)?;
    assert!(verify_peer_introduction(&introducer_pk, &stale_intro).is_err());

    let mut future_intro = intro.clone();
    future_intro.issued_at = now_secs.saturating_add(301);
    sign_peer_introduction(&introducer_key, &mut future_intro)?;
    assert!(verify_peer_introduction(&introducer_pk, &future_intro).is_err());

    let mut tampered_pk = intro.clone();
    tampered_pk.peer_pk = wrong_pk;
    assert!(verify_peer_introduction(&introducer_pk, &tampered_pk).is_err());

    let mut tampered_tk = intro.clone();
    tampered_tk.client_ticket = "dd".repeat(32);
    assert!(verify_peer_introduction(&introducer_pk, &tampered_tk).is_err());

    let mut tampered_ep = intro.clone();
    tampered_ep
        .direct_endpoints
        .push("ws://192.168.1.99:50000/ws".into());
    assert!(verify_peer_introduction(&introducer_pk, &tampered_ep).is_err());

    let mut tampered_ts = intro.clone();
    tampered_ts.issued_at += 1;
    assert!(verify_peer_introduction(&introducer_pk, &tampered_ts).is_err());
    Ok(())
}

#[test]
fn direct_endpoints_exclude_and_reject_cgnat_100_64_slash_10() -> Result<()> {
    use super::{
        crypto::{
            PairToken, PeerIntroduction, sign_peer_introduction, validate_direct_ws_url,
            verify_peer_introduction,
        },
        direct::{advertise_endpoints, ipv4_tier},
    };
    use std::net::{Ipv4Addr, SocketAddr};
    use workbench_protocol::SigningKey;

    // RFC1918 LAN IPv4 addresses get priority 0.
    for lan_ip in [
        Ipv4Addr::new(192, 168, 1, 9),
        Ipv4Addr::new(10, 0, 0, 5),
        Ipv4Addr::new(172, 16, 0, 2),
        Ipv4Addr::new(172, 31, 255, 254),
    ] {
        assert_eq!(
            ipv4_tier(lan_ip),
            Some(0),
            "expected LAN tier 0 for {lan_ip}"
        );
    }

    // Non-CGNAT routable IPv4 outside 100.64.0.0/10 boundaries remain tier 1.
    assert_eq!(ipv4_tier(Ipv4Addr::new(100, 63, 255, 255)), Some(1));
    assert_eq!(ipv4_tier(Ipv4Addr::new(100, 128, 0, 0)), Some(1));

    // Entire 100.64.0.0/10 CGNAT range is excluded from direct endpoint enumeration.
    for cgnat_ip in [
        Ipv4Addr::new(100, 64, 0, 0),
        Ipv4Addr::new(100, 64, 1, 9),
        Ipv4Addr::new(100, 100, 100, 100),
        Ipv4Addr::new(100, 127, 255, 255),
    ] {
        assert_eq!(
            ipv4_tier(cgnat_ip),
            None,
            "expected {cgnat_ip} to be excluded"
        );
        let cgnat_url = format!("ws://{cgnat_ip}:50000/ws");
        assert!(
            validate_direct_ws_url(&cgnat_url).is_err(),
            "expected {cgnat_url} to be rejected"
        );
    }

    let advertised = advertise_endpoints(SocketAddr::from(([100, 64, 1, 9], 50000)));
    for ep in &advertised {
        let parsed = validate_direct_ws_url(ep)?;
        if let Some(url::Host::Ipv4(v4)) = parsed.host() {
            assert!(
                !(v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1])),
                "advertised CGNAT address {ep}"
            );
        }
    }

    assert!(validate_direct_ws_url("ws://192.168.1.9:50000/ws").is_ok());

    let cgnat_token = PairToken::DirectLan {
        endpoint: "ws://100.64.1.9:49152/ws".into(),
        pc: "pc-lan".into(),
        tk: "aa".repeat(32),
        invite: "bb".repeat(16),
    };
    assert!(cgnat_token.format().is_err());
    assert!(
        PairToken::parse(&format!(
            "avalonz1-lan://100.64.1.9:49152?pc=pc-lan&tk={}&invite={}",
            "aa".repeat(32),
            "bb".repeat(16),
        ))
        .is_err()
    );

    let introducer_key = SigningKey::from_bytes(&[11u8; 32]);
    let introducer_pk = hex::encode(introducer_key.verifying_key().as_bytes());
    let peer_key = SigningKey::from_bytes(&[33u8; 32]);
    let mut intro = PeerIntroduction::default();
    intro.introducer_pc = "pc-a".into();
    intro.peer_pc = "pc-c".into();
    intro.peer_name = "Desktop".into();
    intro.peer_pk = hex::encode(peer_key.verifying_key().as_bytes());
    intro.relay_url = "wss://relay.example/ws".into();
    intro.client_ticket = "cc".repeat(32);
    intro.direct_endpoints = vec!["ws://100.64.1.9:50000/ws".into()];
    intro.issued_at = (crate::state::now().max(0) as u64) / 1000;
    sign_peer_introduction(&introducer_key, &mut intro)?;
    assert!(verify_peer_introduction(&introducer_pk, &intro).is_err());
    Ok(())
}

#[test]
fn personal_pairing_auto_infers_device_kind_rejects_legacy_modes_and_enforces_files_security()
-> Result<()> {
    use crate::remote_storage::{Device, request, visible_topic};
    use workbench_protocol::{CAP_PEER_V2, SigningKey};

    let mut h = Host::new();

    let dir_listed = tempfile::tempdir()?;
    let dir_unlisted = tempfile::tempdir()?;
    let root_listed = std::fs::canonicalize(dir_listed.path())?
        .to_string_lossy()
        .into_owned();

    for path in [dir_listed.path(), dir_unlisted.path()] {
        crate::project::git(path, &["init"])?;
        crate::project::git(path, &["config", "user.email", "test@avalonz.dev"])?;
        crate::project::git(path, &["config", "user.name", "Tester"])?;
    }
    std::fs::create_dir_all(dir_listed.path().join("src"))?;
    std::fs::write(
        dir_listed.path().join("src/lib.rs"),
        "pub fn ok() -> u32 { 42 }\n",
    )?;
    std::fs::write(
        dir_listed.path().join("src/huge.bin"),
        vec![b'a'; 2 * 1024 * 1024 + 64],
    )?;
    std::fs::write(dir_unlisted.path().join("secret.txt"), "top-secret\n")?;
    crate::project::git(dir_listed.path(), &["add", "src/lib.rs"])?;
    crate::project::git(dir_listed.path(), &["commit", "-m", "init listed"])?;
    crate::project::git(dir_unlisted.path(), &["add", "."])?;
    crate::project::git(dir_unlisted.path(), &["commit", "-m", "init unlisted"])?;

    crate::repo::request(&h.st, "/open", &json!({"path": &root_listed}))?;
    let canon_listed = h.st.read(|db| {
        Ok(db.query_row("SELECT root FROM listed_projects LIMIT 1", [], |r| {
            r.get::<_, String>(0)
        })?)
    })?;
    let canon_unlisted = std::fs::canonicalize(dir_unlisted.path())?
        .to_string_lossy()
        .into_owned();
    h.st.read(|db| {
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&canon_unlisted])?;
        Ok(())
    })?;
    h.add_session(&canon_listed, "sess-1", "个人会话");

    // Helper to pair & approve a device (testing auto-inferred deviceKind and legacy mode rejection).
    let mut pair_device =
        |idx: u8, dev_id: &str, name: &str, is_pc: bool| -> Result<(String, String)> {
            let invite = h.invite();
            let conn = format!("{:032x}", 500 + usize::from(idx));
            let seed_bytes = [idx.wrapping_add(70); 32];
            let seed_hex = hex::encode(seed_bytes);
            let pk_hex = hex::encode(
                SigningKey::from_bytes(&seed_bytes)
                    .verifying_key()
                    .as_bytes(),
            );
            h.input(json!({"kind": "peer_state", "conn": &conn, "online": true}));
            let hs = ClientHandshake::start_with_entropy(
                dev_id,
                &seed_hex,
                &h.cfg.pc,
                &conn,
                &invite,
                None,
                [idx.wrapping_add(90); 32],
                vector::SALT,
            )?;
            h.input(json!({"kind": "handshake", "conn": &conn, "data": hs.hello()}));
            let ack = h.room.out.pop().unwrap().into_text();
            let (mut client, open) = Phone::accept(hs, &ack["data"]);
            h.input(json!({"kind": "handshake", "conn": &conn, "data": open}));
            let mut proof_msg = json!({
                "kind": "client_proof",
                "sig": client.client_sig,
                "device_name": name,
            });
            if is_pc {
                proof_msg["caps"] = json!([CAP_PEER_V2]);
            }
            let proof = client.seal(&proof_msg);
            h.input(json!({"kind": "frame", "conn": &conn, "data": proof}));
            assert_eq!(
                client.read(&h.room.out.pop().unwrap().into_text())["kind"],
                "pair_pending"
            );
            let pending_status = h.status();
            let expected_kind = if is_pc { "owner_pc" } else { "mobile" };
            assert_eq!(pending_status["pending"]["deviceKind"], expected_kind);

            // Legacy collaborator/reviewer modes must be rejected without consuming pending pairing.
            for legacy_mode in ["collaborator", "reviewer"] {
                assert!(
                    h.local(
                        "/remote/approve",
                        json!({
                            "transcript": hex::encode(client.transcript),
                            "mode": legacy_mode,
                        }),
                    )
                    .is_err(),
                    "legacy mode {legacy_mode} must be rejected"
                );
            }

            // Approving with mode omitted auto-infers mobile vs owner_pc from handshake capabilities.
            let approved_status = h.local(
                "/remote/approve",
                json!({"transcript": hex::encode(client.transcript)}),
            )?;
            let device_row = approved_status["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["id"] == dev_id)
                .expect("approved device row");
            assert_eq!(device_row["kind"], expected_kind);
            let ok = client.read(&h.room.out.pop().unwrap().into_text());
            assert_eq!(ok["kind"], "pair_ok");
            if is_pc {
                assert!(ok["mutual_grant"].is_object());
            }
            Ok((dev_id.to_owned(), pk_hex))
        };

    let (mob_id, mob_pk) = pair_device(1, "dev-mobile", "My Phone", false)?;
    let (own_id, own_pk) = pair_device(2, "dev-owner-pc", "My Second PC", true)?;

    let mobile = Device {
        id: &mob_id,
        public_key: &mob_pk,
    };
    let owner = Device {
        id: &own_id,
        public_key: &own_pk,
    };

    for dev in [&mobile, &owner] {
        assert_eq!(
            request(&h.st, dev, "/projects", json!({}))?,
            json!([&canon_listed])
        );
        assert!(visible_topic(&h.st, dev, &canon_listed)?);
        assert!(!visible_topic(&h.st, dev, &canon_unlisted)?);
        assert!(request(&h.st, dev, "/peers/overview", json!({})).is_ok());

        let listed_files = request(
            &h.st,
            dev,
            "/files/list",
            json!({"root": &canon_listed, "path": "src"}),
        )?;
        assert!(
            listed_files
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["path"] == "src/lib.rs" && e["kind"] == "file")
        );
        let file_text = request(
            &h.st,
            dev,
            "/files/read",
            json!({"root": &canon_listed, "path": "src/lib.rs"}),
        )?;
        assert_eq!(file_text, json!("pub fn ok() -> u32 { 42 }\n"));

        // Path traversal (..), unlisted repo, and >2 MiB file MUST all be rejected.
        assert!(
            request(
                &h.st,
                dev,
                "/files/read",
                json!({"root": &canon_listed, "path": "../outside.txt"}),
            )
            .is_err()
        );
        assert!(
            request(
                &h.st,
                dev,
                "/files/read",
                json!({"root": &canon_unlisted, "path": "secret.txt"}),
            )
            .is_err()
        );
        assert!(
            request(
                &h.st,
                dev,
                "/files/read",
                json!({"root": &canon_listed, "path": "src/huge.bin"}),
            )
            .is_err()
        );
    }

    request(
        &h.st,
        &mobile,
        "/coordinator",
        json!({"action": "rename", "root": &canon_listed, "requirement": "sess-1", "text": "手机重命名"}),
    )?;
    assert!(request(&h.st, &owner, "/offload/profile", json!({})).is_err());
    Ok(())
}
