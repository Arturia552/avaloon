use super::*;

impl PeerPool {
    pub(crate) fn accept_introduction(self: &Arc<Self>, body: &Value) -> Result<Value> {
        let intro: PeerIntroduction = if let Some(raw_intro) = body.get("introduction") {
            serde_json::from_value(raw_intro.clone()).context("引荐数据格式无效")?
        } else {
            let peer_pc = body
                .get("peerPc")
                .or_else(|| body.get("peer_pc"))
                .or_else(|| body.get("peerId"))
                .and_then(Value::as_str)
                .context("缺少引荐节点标识")?;
            self.introductions
                .lock()
                .expect("introductions lock poisoned")
                .get(peer_pc)
                .cloned()
                .context("未找到待确认的节点引荐记录")?
        };

        let local_pc = self
            .local
            .lock()
            .expect("local identity lock poisoned")
            .pc_id
            .clone();
        ensure!(intro.peer_pc != local_pc, "不能引荐当前本机");

        self.st.write_silent(|db| {
            let introducer_pk: Option<String> = db
                .query_row(
                    "SELECT host_public_key FROM remote_peers WHERE pc_id=? AND role='owner'",
                    [&intro.introducer_pc],
                    |r| r.get(0),
                )
                .optional()?
                .or_else(|| {
                    db.query_row(
                        "SELECT public_key FROM remote_devices WHERE id=? AND kind='owner_pc'",
                        [&intro.introducer_pc],
                        |r| r.get(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                });
            let introducer_pk = introducer_pk.context("引荐方并非已信任的自有设备")?;
            verify_peer_introduction(&introducer_pk, &intro)?;

            let time = now();
            let eps_json = serde_json::to_string(&intro.direct_endpoints)?;
            let peer_rows = db.execute(
                "INSERT INTO remote_peers(
                    pc_id, name, host_public_key, relay_url, client_ticket,
                    direct_endpoints, role, created_at, last_seen_at
                 ) VALUES(?,?,?,?,?,?,'owner',?,?)
                 ON CONFLICT(pc_id) DO UPDATE SET
                    name=excluded.name,
                    relay_url=CASE WHEN excluded.relay_url!='' THEN excluded.relay_url ELSE remote_peers.relay_url END,
                    client_ticket=CASE WHEN excluded.client_ticket!='' THEN excluded.client_ticket ELSE remote_peers.client_ticket END,
                    direct_endpoints=excluded.direct_endpoints,
                    role='owner',
                    last_seen_at=excluded.last_seen_at
                 WHERE remote_peers.host_public_key=excluded.host_public_key",
                params![
                    intro.peer_pc,
                    intro.peer_name,
                    intro.peer_pk,
                    intro.relay_url,
                    intro.client_ticket,
                    eps_json,
                    time,
                    time,
                ],
            )?;
            ensure!(peer_rows == 1, "被引荐设备公钥与已有记录冲突");

            let dev_ticket = random_hex(32)?;
            let dev_rows = db.execute(
                "INSERT INTO remote_devices(
                    id, name, public_key, created_at, last_seen_at, kind, client_ticket
                 ) VALUES(?,?,?,?,?,'owner_pc',?)
                 ON CONFLICT(id) DO UPDATE SET
                    name=excluded.name,
                    last_seen_at=excluded.last_seen_at,
                    kind='owner_pc',
                    client_ticket=CASE
                        WHEN remote_devices.client_ticket!='' THEN remote_devices.client_ticket
                        ELSE excluded.client_ticket
                    END
                 WHERE remote_devices.public_key=excluded.public_key",
                params![
                    intro.peer_pc,
                    intro.peer_name,
                    intro.peer_pk,
                    time,
                    time,
                    dev_ticket,
                ],
            )?;
            ensure!(dev_rows == 1, "被引荐设备已绑定其他本地公钥");
            db.execute(
                "DELETE FROM pending_peer_intros WHERE peer_pc=?",
                [&intro.peer_pc],
            )?;
            Ok(())
        })?;
        self.st.auth_cache.invalidate_device(&intro.peer_pc);
        let _ = self.tickets.refresh_devices(&self.st);

        self.introductions
            .lock()
            .expect("introductions lock poisoned")
            .remove(&intro.peer_pc);
        self.st.notify("remote");
        self.st.notify("*");
        self.sync_workers();
        self.refresh_peer(&intro.peer_pc);

        Ok(json!({
            "ok": true,
            "peerId": intro.peer_pc,
            "peers": self.peer_summaries()?,
        }))
    }

    pub(crate) async fn connect_pair(self: &Arc<Self>, body: &Value) -> Result<Value> {
        ensure!(!self.is_shutdown(), "连接池已关闭");
        let resolved = resolve_outbound_pair_target(body).await?;
        let local = self
            .local
            .lock()
            .expect("local identity lock poisoned")
            .clone();
        ensure!(resolved.pc != local.pc_id, "不能与当前本机自身配对");

        // Cancel any previous in-flight outbound pairing request.
        if let Some(prev) = self
            .outbound_pending
            .lock()
            .expect("outbound pending lock poisoned")
            .take()
        {
            let _ = prev.cancel_tx.send(true);
            prev.task.abort();
        }

        let conn = random_hex(16)?;
        let ws_url = if resolved.is_direct || resolved.endpoint.starts_with("ws://") {
            let base = build_direct_client_ws_url(&resolved.endpoint, &resolved.pc, &conn)?;
            if resolved.lan_uninvited {
                format!("{base}&pair=1")
            } else {
                base
            }
        } else {
            build_client_ws_url(&resolved.endpoint, &resolved.pc, &conn)?
        };

        let (mut socket, server_binary) =
            dial_ws(&ws_url, &resolved.tk, RELAY_CONNECT_TIMEOUT).await?;
        let handshake = ClientHandshake::start(
            &local.pc_id,
            &local.secret_key_hex,
            &resolved.pc,
            &conn,
            &resolved.invite,
            None,
        )?;
        let hello_wire = json!({
            "kind": "handshake",
            "conn": &conn,
            "data": handshake.hello(),
        })
        .to_string();
        time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(hello_wire.into()))).await??;

        let ack_msg = recv_handshake_ack(&mut socket, &conn).await?;
        let mut established = handshake.accept_ack(&ack_msg)?;
        if let Some(fp) = &resolved.pk_fingerprint {
            ensure!(
                established.host_pk().starts_with(fp.as_str()),
                "局域网节点公钥指纹与发现记录不匹配"
            );
        }

        let open_wire = json!({
            "kind": "handshake",
            "conn": &conn,
            "data": established.open(),
        })
        .to_string();
        time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(open_wire.into()))).await??;

        let local_caps = client_caps(server_binary);
        let cap_names = merge_cap_names(local_caps, PeerCaps::all());
        let local_device_ticket = random_hex(32)?;
        let proof = json!({
            "kind": "client_proof",
            "sig": established.client_sig(),
            "device_name": &local.name,
            "caps": cap_names,
            "peer_info": local.peer_info_json_with_ticket(&local_device_ticket),
        });
        let proof_wire = established.channel_mut().seal_frame_wire(&conn, &proof)?;
        time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(proof_wire.into()))).await??;

        let pending_reply = recv_encrypted_control(&mut socket, established.channel_mut()).await?;
        if pending_reply["kind"] == "pair_end" {
            bail!("对端已拒绝或取消配对");
        }
        ensure!(
            pending_reply["kind"] == "pair_pending",
            "对端返回未知的配对状态"
        );

        let session_id = hex::encode(established.transcript());
        let code = established.code().to_owned();
        let host_pk = established.host_pk().to_owned();
        let expires_at = Instant::now() + Duration::from_secs(avaloon_protocol::PAIR_TTL_SECONDS);
        let require_local = body["requireLocalApprove"].as_bool().unwrap_or(false);
        let (approve_tx, mut approve_rx) = watch::channel(!require_local);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        let peer_name = body
            .get("peerName")
            .or_else(|| body.get("pcName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&resolved.pc)
            .to_owned();

        let pool = self.clone();
        let session_id_bg = session_id.clone();
        let target_pc = resolved.pc.clone();
        let endpoint = resolved.endpoint.clone();
        let tk = resolved.tk.clone();
        let is_direct = resolved.is_direct;
        let host_pk_bg = host_pk.clone();
        let mut channel = established.into_channel();

        let mut guard = self
            .outbound_pending
            .lock()
            .expect("outbound pending lock poisoned");
        if self.is_shutdown() {
            drop(guard);
            let _ = time::timeout(Duration::from_secs(1), socket.close(None)).await;
            bail!("连接池已关闭");
        }
        if let Some(prev) = guard.take() {
            let _ = prev.cancel_tx.send(true);
            prev.task.abort();
        }
        let task = self.rt.spawn(async move {
            let outcome = wait_for_pair_completion(
                &mut socket,
                &mut channel,
                expires_at,
                &mut approve_rx,
                &mut cancel_rx,
            )
            .await;
            let _ = time::timeout(Duration::from_secs(1), socket.close(None)).await;
            {
                let mut guard = pool
                    .outbound_pending
                    .lock()
                    .expect("outbound pending lock poisoned");
                if guard
                    .as_ref()
                    .is_some_and(|p| p.session_id == session_id_bg)
                {
                    *guard = None;
                }
            }
            if let Ok(pair_ok) = outcome
                && !pool.is_shutdown()
            {
                let pool_blocking = pool.clone();
                match tokio::task::spawn_blocking(move || {
                    if pool_blocking.is_shutdown() {
                        return Ok::<(), anyhow::Error>(());
                    }
                    persist_outbound_pair_ok(
                        &pool_blocking,
                        &target_pc,
                        &host_pk_bg,
                        &endpoint,
                        &tk,
                        is_direct,
                        &local_device_ticket,
                        &pair_ok,
                    )?;
                    pool_blocking.sync_workers();
                    pool_blocking.refresh_peer(&target_pc);
                    Ok::<(), anyhow::Error>(())
                })
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => log::warn!("保存配对节点失败: {e:#}"),
                    Err(e) => log::warn!("保存配对节点任务异常: {e}"),
                }
            }
            pool.st.notify("remote");
            pool.st.notify("*");
        });
        *guard = Some(OutboundPairEntry {
            session_id: session_id.clone(),
            peer_id: resolved.pc.clone(),
            peer_name: peer_name.clone(),
            code: code.clone(),
            host_public_key: host_pk.clone(),
            expires_at,
            approve_tx,
            cancel_tx,
            task,
        });
        drop(guard);
        self.st.notify("remote");

        Ok(json!({
            "sessionId": session_id,
            "peerId": resolved.pc,
            "peerName": peer_name,
            "code": code,
            "hostPublicKey": host_pk,
            "status": "pending",
        }))
    }

    pub(crate) fn approve_outbound(&self, body: &Value) -> Result<Value> {
        let wanted = body.get("sessionId").and_then(Value::as_str);
        let guard = self
            .outbound_pending
            .lock()
            .expect("outbound pending lock poisoned");
        let entry = guard.as_ref().context("当前无待确认的出站配对会话")?;
        if let Some(id) = wanted {
            ensure!(entry.session_id == id, "配对会话已变更");
        }
        let _ = entry.approve_tx.send(true);
        Ok(json!({"ok": true, "sessionId": entry.session_id}))
    }

    pub(crate) fn cancel_outbound(&self, body: &Value) -> Result<Value> {
        let wanted = body.get("sessionId").and_then(Value::as_str);
        let mut guard = self
            .outbound_pending
            .lock()
            .expect("outbound pending lock poisoned");
        if let Some(entry) = guard.as_ref()
            && let Some(id) = wanted
        {
            ensure!(entry.session_id == id, "配对会话已变更");
        }
        if let Some(entry) = guard.take() {
            let _ = entry.cancel_tx.send(true);
        }
        drop(guard);
        self.st.notify("remote");
        Ok(json!({"ok": true}))
    }
}

struct ResolvedPairTarget {
    endpoint: String,
    pc: String,
    tk: String,
    invite: String,
    is_direct: bool,
    lan_uninvited: bool,
    pk_fingerprint: Option<String>,
}

async fn resolve_outbound_pair_target(body: &Value) -> Result<ResolvedPairTarget> {
    let explicit_endpoint = body
        .get("endpoint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(raw_token) = body
        .get("token")
        .or_else(|| body.get("pairToken"))
        .or_else(|| body.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| {
            !(explicit_endpoint.is_some() && (s.starts_with("ws://") || s.starts_with("wss://")))
        })
    {
        match PairToken::parse(raw_token)? {
            PairToken::Link(link) => {
                return Ok(ResolvedPairTarget {
                    endpoint: link.url,
                    pc: link.pc,
                    tk: link.tk,
                    invite: link.invite,
                    is_direct: false,
                    lan_uninvited: false,
                    pk_fingerprint: None,
                });
            }
            PairToken::DirectLan {
                endpoint,
                pc,
                tk,
                invite,
            } => {
                return Ok(ResolvedPairTarget {
                    endpoint,
                    pc,
                    tk,
                    invite,
                    is_direct: true,
                    lan_uninvited: false,
                    pk_fingerprint: None,
                });
            }
            PairToken::RelayShortCode { host, code } => {
                return redeem_short_code(&host, &code).await;
            }
        }
    }

    // Explicit fields: either invited { endpoint, pcId, tk, invite } or uninvited LAN discovery { endpoint, pcId, pkFingerprint? }.
    let endpoint = field(body, "endpoint")?.trim().to_owned();
    let is_direct = validate_direct_ws_url(&endpoint).is_ok();
    if !is_direct {
        validate_relay_url(&endpoint)?;
    }
    let pc = body
        .get("pcId")
        .or_else(|| body.get("peerId"))
        .and_then(Value::as_str)
        .context("缺少 pcId")?
        .to_owned();
    ensure!(valid_id(&pc), "无效的协议字段");
    let tk_opt = body
        .get("tk")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let invite_opt = body
        .get("invite")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(tk_raw), Some(invite_raw)) = (tk_opt, invite_opt) {
        decode::<32>(tk_raw)?;
        decode::<16>(invite_raw)?;
        return Ok(ResolvedPairTarget {
            endpoint,
            pc,
            tk: tk_raw.to_owned(),
            invite: invite_raw.to_owned(),
            is_direct,
            lan_uninvited: false,
            pk_fingerprint: None,
        });
    }

    let parsed_ep = validate_direct_ws_url(&endpoint)?;
    ensure!(
        parsed_ep.scheme() == "ws",
        "免口令直连配对仅支持局域网 ws:// 地址"
    );
    let pk_fingerprint = body
        .get("pkFingerprint")
        .or_else(|| body.get("pk_fingerprint"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(fp) = &pk_fingerprint {
        ensure!(
            (8..=64).contains(&fp.len())
                && fp
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
            "无效的节点公钥指纹"
        );
    }
    Ok(ResolvedPairTarget {
        endpoint,
        pc,
        tk: String::new(),
        invite: random_hex(16)?,
        is_direct: true,
        lan_uninvited: true,
        pk_fingerprint,
    })
}

async fn redeem_short_code(host: &str, code: &str) -> Result<ResolvedPairTarget> {
    let host_owned = host.to_owned();
    let code_owned = code.to_owned();
    tokio::task::spawn_blocking(move || {
        let is_loopback = host_owned.starts_with("127.0.0.1:")
            || host_owned.starts_with("localhost:")
            || host_owned == "127.0.0.1"
            || host_owned == "localhost";
        let http_scheme = if is_loopback { "http" } else { "https" };
        let url = format!("{http_scheme}://{host_owned}/pair?code={code_owned}");
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(Duration::from_secs(8))
            .build();
        let resp = match agent.get(&url).call() {
            Ok(resp) => resp,
            Err(ureq::Error::Status(429, _)) => bail!("尝试过于频繁，请稍后重试"),
            Err(ureq::Error::Status(404, _)) => bail!("短码已过期或已使用"),
            Err(e) => bail!("短码兑换失败: {e}"),
        };
        let bundle: Value = resp.into_json().context("中继短码响应无效")?;
        if is_loopback {
            let obj = bundle.as_object().context("中继响应无效")?;
            ensure!(obj.len() == 3, "中继响应无效");
            let pc = field(&bundle, "pc")?.to_owned();
            let tk = field(&bundle, "tk")?.to_owned();
            let invite = field(&bundle, "invite")?.to_owned();
            ensure!(valid_id(&pc), "中继响应无效");
            decode::<32>(&tk)?;
            decode::<16>(&invite)?;
            return Ok(ResolvedPairTarget {
                endpoint: format!("ws://{host_owned}/ws"),
                pc,
                tk,
                invite,
                is_direct: true,
                lan_uninvited: false,
                pk_fingerprint: None,
            });
        }
        let link: PairLink = validate_redeem_bundle(&host_owned, &bundle)?;
        Ok(ResolvedPairTarget {
            endpoint: link.url,
            pc: link.pc,
            tk: link.tk,
            invite: link.invite,
            is_direct: false,
            lan_uninvited: false,
            pk_fingerprint: None,
        })
    })
    .await?
}

async fn wait_for_pair_completion(
    socket: &mut WsSocket,
    channel: &mut ClientChannel,
    expires_at: Instant,
    approve_rx: &mut watch::Receiver<bool>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Value> {
    let mut received_pair_ok: Option<Value> = None;
    let mut heartbeat = time::interval(Duration::from_secs(avaloon_protocol::HEARTBEAT_SECS));
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
        if *cancel_rx.borrow() {
            bail!("已取消配对");
        }
        if let Some(ok) = &received_pair_ok
            && *approve_rx.borrow()
        {
            return Ok(ok.clone());
        }
        tokio::select! {
            biased;
            _ = time::sleep_until(expires_at) => bail!("配对等待超时"),
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    bail!("已取消配对");
                }
            }
            _ = approve_rx.changed() => {
                if let Some(ok) = &received_pair_ok
                    && *approve_rx.borrow()
                {
                    return Ok(ok.clone());
                }
            }
            _ = heartbeat.tick() => {
                let ping = json!({"kind": "ping", "ts": now()}).to_string();
                time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(ping.into()))).await??;
            }
            incoming = socket.next() => {
                let msg = incoming.context("配对连接已关闭")??;
                match msg {
                    Message::Text(text) => {
                        let val: Value = serde_json::from_str(&text)?;
                        match val.get("kind").and_then(Value::as_str) {
                            Some("ping") => {
                                if let Some(ts) = val["ts"].as_u64() {
                                    let pong = json!({"kind": "pong", "ts": ts}).to_string();
                                    time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(pong.into()))).await??;
                                }
                            }
                            Some("pong") => {}
                            Some("frame") => {
                                let data = val["data"].as_str().context("缺少密文")?;
                                let plain = channel.open_json(data)?;
                                match plain.get("kind").and_then(Value::as_str) {
                                    Some("pair_ok") => {
                                        received_pair_ok = Some(plain);
                                    }
                                    Some("pair_end") => {
                                        bail!("对端拒绝或取消了配对");
                                    }
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                    Message::Ping(d) => {
                        time::timeout(WRITE_TIMEOUT, socket.send(Message::Pong(d))).await??;
                    }
                    Message::Pong(_) => {}
                    Message::Close(_) => bail!("配对连接已断开"),
                    _ => {}
                }
            }
        }
    }
}

pub(in crate::gateway) fn persist_outbound_pair_ok(
    pool: &PeerPool,
    target_pc: &str,
    verified_host_pk: &str,
    dialed_endpoint: &str,
    dialed_ticket: &str,
    is_direct: bool,
    local_device_ticket: &str,
    pair_ok: &Value,
) -> Result<()> {
    let pc_name = pair_ok
        .get("pc_name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(target_pc)
        .to_owned();

    let mutual: Option<MutualGrantPayload> = pair_ok
        .get("mutual_grant")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()?;

    if let Some(grant) = &mutual {
        grant.validate()?;
        ensure!(
            grant.host_pc == target_pc && grant.host_pk == verified_host_pk,
            "双向授权身份与加密握手公钥不一致"
        );
    }

    if let Some(raw_role) = pair_ok.get("role").and_then(Value::as_str) {
        ensure!(raw_role == "owner", "仅支持配对自有 PC");
    }

    let (relay_url, client_ticket, mut direct_endpoints) = if let Some(grant) = &mutual {
        (
            grant.relay_url.clone(),
            grant.client_ticket.clone(),
            grant.direct_endpoints.clone(),
        )
    } else {
        let advertised = pair_ok
            .get("direct_endpoints")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|ep| validate_direct_ws_url(ep).is_ok())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let relay = if is_direct {
            String::new()
        } else {
            dialed_endpoint.to_owned()
        };
        let ticket = if !dialed_ticket.is_empty() {
            dialed_ticket.to_owned()
        } else {
            pair_ok
                .get("client_ticket")
                .and_then(Value::as_str)
                .filter(|tk| decode::<32>(tk).is_ok())
                .unwrap_or("")
                .to_owned()
        };
        (relay, ticket, advertised)
    };

    if is_direct && !direct_endpoints.iter().any(|ep| ep == dialed_endpoint) {
        direct_endpoints.insert(0, dialed_endpoint.to_owned());
    }
    direct_endpoints.truncate(8);
    let eps_json = serde_json::to_string(&direct_endpoints)?;
    let time = now();
    let dev_ticket = if decode::<32>(local_device_ticket).is_ok() {
        local_device_ticket.to_owned()
    } else {
        random_hex(32)?
    };

    pool.st.write_silent(|db| {
        let rows = db.execute(
            "INSERT INTO remote_peers(
                pc_id, name, host_public_key, relay_url, client_ticket,
                direct_endpoints, role, created_at, last_seen_at
             ) VALUES(?,?,?,?,?,?,'owner',?,?)
             ON CONFLICT(pc_id) DO UPDATE SET
                name=excluded.name,
                relay_url=CASE WHEN excluded.relay_url!='' THEN excluded.relay_url ELSE remote_peers.relay_url END,
                client_ticket=excluded.client_ticket,
                direct_endpoints=excluded.direct_endpoints,
                role='owner',
                last_seen_at=excluded.last_seen_at
             WHERE remote_peers.host_public_key=excluded.host_public_key",
            params![
                target_pc,
                pc_name,
                verified_host_pk,
                relay_url,
                client_ticket,
                eps_json,
                time,
                time,
            ],
        )?;
        ensure!(rows == 1, "远端主机公钥与本地已有记录冲突");

        db.execute(
            "DELETE FROM pending_peer_intros WHERE peer_pc=?",
            [target_pc],
        )?;

        if let Some(grant) = &mutual {
            let dev_rows = db.execute(
                "INSERT INTO remote_devices(
                    id, name, public_key, created_at, last_seen_at, kind, client_ticket
                 ) VALUES(?,?,?,?,?,'owner_pc',?)
                 ON CONFLICT(id) DO UPDATE SET
                    name=excluded.name,
                    last_seen_at=excluded.last_seen_at,
                    kind='owner_pc',
                    client_ticket=excluded.client_ticket
                 WHERE remote_devices.public_key=excluded.public_key",
                params![
                    grant.host_pc,
                    grant.host_name,
                    grant.host_pk,
                    time,
                    time,
                    dev_ticket,
                ],
            )?;
            ensure!(dev_rows == 1, "自有主机设备公钥冲突");

            let mut stmt = db.prepare(
                "SELECT pc_id FROM remote_peers WHERE role='owner' AND pc_id != ?",
            )?;
            let other_owners = stmt
                .query_map([target_pc], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for other_pc in &other_owners {
                db.execute(
                    "INSERT INTO pending_outbound_intros(target_pc_id, intro_peer_pc, issued_at)
                     VALUES(?,?,?)
                     ON CONFLICT(target_pc_id, intro_peer_pc) DO UPDATE SET issued_at=excluded.issued_at",
                    params![other_pc, target_pc, time],
                )?;
                db.execute(
                    "INSERT INTO pending_outbound_intros(target_pc_id, intro_peer_pc, issued_at)
                     VALUES(?,?,?)
                     ON CONFLICT(target_pc_id, intro_peer_pc) DO UPDATE SET issued_at=excluded.issued_at",
                    params![target_pc, other_pc, time],
                )?;
            }
        }
        Ok(())
    })?;

    pool.introductions
        .lock()
        .expect("introductions lock poisoned")
        .remove(target_pc);

    if let Some(grant) = &mutual {
        pool.st.auth_cache.invalidate_device(&grant.host_pc);
        let _ = pool.tickets.refresh_devices(&pool.st);
    }

    if mutual.is_some()
        && let Some(arr) = pair_ok.get("introductions").and_then(Value::as_array)
    {
        for raw in arr {
            if let Ok(intro) = serde_json::from_value::<PeerIntroduction>(raw.clone())
                && intro.introducer_pc == target_pc
                && verify_peer_introduction(verified_host_pk, &intro).is_ok()
            {
                pool.store_verified_introduction(intro);
            }
        }
    }
    Ok(())
}
