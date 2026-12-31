use super::{config::Config, room::Room};
use crate::state::State;
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;
use avaloon_protocol::{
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
}

fn test_tunnel_token(account: &str, tunnel: &str, secret: &str) -> String {
    let payload = json!({
        "a": account,
        "t": tunnel,
        "s": secret,
    });
    avaloon_protocol::base64_encode(payload.to_string().as_bytes())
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
        let parsed = avaloon_protocol::parse_pair_link(url).expect("valid pair link");
        assert_eq!(parsed.url, format!("wss://{}/ws", self.cfg.tunnel_domain));
        assert!(super::crypto::decode::<32>(&parsed.tk).is_ok());
        assert_ne!(parsed.tk, self.cfg.direct_only_ticket("client"));
        assert!(self.room.tickets().valid_client_ticket(&parsed.tk));
        parsed.invite
    }

    fn join(&mut self, conn: &str, invite: &str) -> Phone {
        self.input(json!({"kind":"peer_state","conn":conn,"online":true}));
        let pinned = invite.is_empty().then(|| self.host_pk());
        let handshake = start_client(&self.cfg.pc, conn, invite, pinned.as_deref());
        self.input(json!({"kind":"handshake","conn":conn,"data":handshake.hello()}));
        let ack = self.room.out.pop().unwrap().into_text();
        self.finish_join(conn, handshake, &ack)
    }

    fn finish_join(&mut self, conn: &str, handshake: ClientHandshake, ack: &Value) -> Phone {
        let (mut phone, open) = Phone::accept(handshake, &ack["data"]);
        self.input(json!({"kind":"handshake","conn":conn,"data":open}));
        let proof = phone.seal(&phone.proof());
        self.input(json!({"kind":"frame","conn":conn,"data":proof}));
        phone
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
fn pair_token_formats_and_signed_peer_introduction_tamper_resistance() -> Result<()> {
    use super::crypto::{
        PairToken, PeerIntroduction, sign_peer_introduction, verify_peer_introduction,
    };
    use avaloon_protocol::{PairLink, SigningKey};

    // 1. PairToken round-trip across all 3 formats + /remote/status pairToken exposure.
    let mut link = PairLink::default();
    link.pc = "pc-host".into();
    link.url = "wss://relay.avaloon.dev/ws".into();
    link.tk = "11".repeat(32);
    link.invite = "22".repeat(16);
    let tok_link = PairToken::Link(link.clone());
    let formatted_link = tok_link.format()?;
    assert!(formatted_link.starts_with("avaloon://pair?"));
    assert_eq!(PairToken::parse(&formatted_link)?, tok_link);

    let tok_short = PairToken::RelayShortCode {
        host: "relay.avaloon.dev:8443".into(),
        code: "AB23CD".into(),
    };
    assert_eq!(
        tok_short.format()?,
        "avaloon1:relay.avaloon.dev:8443#AB23CD"
    );
    assert_eq!(
        PairToken::parse("  avaloon1:relay.avaloon.dev:8443#ab23cd ")?,
        tok_short
    );

    let tok_lan = PairToken::DirectLan {
        endpoint: "ws://192.168.1.50:49152/ws".into(),
        pc: "pc-lan".into(),
        tk: "aa".repeat(32),
        invite: "bb".repeat(16),
    };
    let formatted_lan = tok_lan.format()?;
    assert!(formatted_lan.starts_with("avaloon1-lan://192.168.1.50:49152?"));
    assert_eq!(PairToken::parse(&formatted_lan)?, tok_lan);

    // Verify /remote/status pairToken in Relay shortCode mode and LAN-only mode.
    let mut relay_host = Host::new();
    let _ = relay_host.invite();
    let st_relay = relay_host.status();
    let relay_pt = st_relay["pairToken"].as_str().expect("relay pairToken");
    assert!(
        relay_pt.starts_with("avaloon1:relay.example#"),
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
        lan_pt.starts_with("avaloon1-lan://127.0.0.1:45555?"),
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
