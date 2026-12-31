use super::{
    crypto::{SigningKey, decode},
    direct::ct_eq,
    tunnel::{TunnelStateKind, normalize_tunnel_domain, validate_tunnel_token},
};
use crate::state::{State, rows};
use anyhow::{Context, Result, bail, ensure};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    fmt,
    sync::{Arc, Mutex},
};
use avaloon_protocol::{PairLink, RemoteLink, format_remote_link};

pub(super) const DEFAULT_TUNNEL_PORT: u16 = 8787;
pub(super) const DEFAULT_DIRECT_PORT: u16 = 41821;

#[derive(Default)]
struct IngressTicketsState {
    device_tickets: Vec<String>,
    invite_ticket: Option<String>,
    legacy_client_ticket: String,
    legacy_enabled: bool,
    host_ticket: String,
}

#[derive(Clone, Default)]
pub(super) struct IngressTickets {
    state: Arc<Mutex<IngressTicketsState>>,
}

impl IngressTickets {
    pub(super) fn load(st: &State, cfg: &Config) -> Result<Self> {
        let tickets = Self::default();
        tickets.sync_config(cfg);
        tickets.refresh_devices(st)?;
        Ok(tickets)
    }

    #[cfg(test)]
    pub(super) fn with_static_client_ticket(ticket: String) -> Self {
        Self {
            state: Arc::new(Mutex::new(IngressTicketsState {
                device_tickets: vec![ticket],
                ..IngressTicketsState::default()
            })),
        }
    }

    pub(super) fn sync_config(&self, cfg: &Config) {
        let mut state = self.state.lock().expect("ingress tickets lock poisoned");
        state.legacy_client_ticket = cfg.direct_only_ticket("client");
        state.host_ticket = cfg.direct_only_ticket("host");
    }

    pub(super) fn refresh_devices(&self, st: &State) -> Result<()> {
        let raw_tickets: Vec<String> = st.read_snapshot(|db| {
            let mut stmt = db.prepare_cached("SELECT client_ticket FROM remote_devices")?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let mut device_tickets = Vec::with_capacity(raw_tickets.len());
        let mut has_legacy = false;
        for tk in raw_tickets {
            let trimmed = tk.trim();
            if trimmed.is_empty() {
                has_legacy = true;
            } else if decode::<32>(trimmed).is_ok()
                && !device_tickets.iter().any(|existing| existing == trimmed)
            {
                device_tickets.push(trimmed.to_owned());
            }
        }
        let mut state = self.state.lock().expect("ingress tickets lock poisoned");
        state.device_tickets = device_tickets;
        state.legacy_enabled = has_legacy;
        Ok(())
    }

    pub(super) fn set_invite_ticket(&self, ticket: Option<String>) {
        let mut state = self.state.lock().expect("ingress tickets lock poisoned");
        state.invite_ticket = ticket.filter(|tk| decode::<32>(tk).is_ok());
    }

    pub(super) fn valid_client_ticket(&self, candidate: &str) -> bool {
        if candidate.is_empty() {
            return false;
        }
        let state = self.state.lock().expect("ingress tickets lock poisoned");
        let mut matched = false;
        if let Some(inv) = &state.invite_ticket {
            matched |= ct_eq(inv, candidate);
        }
        if state.legacy_enabled && !state.legacy_client_ticket.is_empty() {
            matched |= ct_eq(&state.legacy_client_ticket, candidate);
        }
        for tk in &state.device_tickets {
            matched |= ct_eq(tk, candidate);
        }
        matched
    }

    pub(super) fn valid_host_ticket(&self, candidate: &str) -> bool {
        if candidate.is_empty() {
            return false;
        }
        let state = self.state.lock().expect("ingress tickets lock poisoned");
        !state.host_ticket.is_empty() && ct_eq(&state.host_ticket, candidate)
    }
}

fn parse_port_field(value: &Value, min: u16, err_msg: &str) -> Result<u16> {
    let raw = match value {
        Value::Number(n) => n.as_u64().with_context(|| err_msg.to_owned())?,
        Value::String(s) => {
            let trimmed = s.trim();
            ensure!(
                !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()),
                "{err_msg}"
            );
            trimmed
                .parse::<u64>()
                .ok()
                .with_context(|| err_msg.to_owned())?
        }
        _ => bail!("{err_msg}"),
    };
    u16::try_from(raw)
        .ok()
        .filter(|&p| p >= min)
        .with_context(|| err_msg.to_owned())
}

pub(super) struct Config {
    pub pc: String,
    pub name: String,
    pub enabled: bool,
    pub tunnel_domain: String,
    tunnel_token: String,
    pub tunnel_port: u16,
    pub direct_port: u16,
    pub allow_cgnat_direct: bool,
    pub cloudflared_path: String,
    pub prevent_sleep: bool,
    pub identity: SigningKey,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("pc", &self.pc)
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("tunnel_domain", &self.tunnel_domain)
            .field("has_tunnel_token", &self.has_tunnel_token())
            .field("tunnel_port", &self.tunnel_port)
            .field("direct_port", &self.direct_port)
            .field("allow_cgnat_direct", &self.allow_cgnat_direct)
            .field("cloudflared_path", &self.cloudflared_path)
            .field("prevent_sleep", &self.prevent_sleep)
            .finish()
    }
}

impl Config {
    pub(super) fn load(st: &State) -> Result<Self> {
        st.write_silent(|db| {
            let (pc, name, identity) = State::ensure_local_identity_in(db)?;
            let (
                enabled,
                prevent_sleep,
                tunnel_domain,
                tunnel_token,
                tunnel_port,
                cloudflared_path,
                direct_port,
                allow_cgnat_direct,
            ): (bool, bool, String, String, i64, String, i64, bool) = db
                .query_row(
                    "SELECT enabled, prevent_sleep,
                            tunnel_domain, tunnel_token, tunnel_port, cloudflared_path,
                            direct_port, allow_cgnat_direct
                     FROM remote_config WHERE id=1",
                    [],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .context("缺少远程配置")?;
            let tunnel_port = u16::try_from(tunnel_port)
                .ok()
                .filter(|&p| p >= 1)
                .unwrap_or(DEFAULT_TUNNEL_PORT);
            let direct_port = u16::try_from(direct_port).unwrap_or(DEFAULT_DIRECT_PORT);
            let tunnel_domain = tunnel_domain.trim().to_owned();
            Ok(Self {
                pc,
                identity,
                enabled,
                name,
                tunnel_domain,
                tunnel_token,
                tunnel_port,
                direct_port,
                allow_cgnat_direct,
                cloudflared_path,
                prevent_sleep,
            })
        })
    }

    pub(super) fn public_key_hex(&self) -> String {
        hex::encode(self.identity.verifying_key().as_bytes())
    }

    pub(super) fn secret_key_hex(&self) -> String {
        hex::encode(self.identity.to_bytes())
    }

    pub(super) fn save(&mut self, st: &State, body: &Value) -> Result<()> {
        let enabled = body["enabled"].as_bool().context("缺少 enabled")?;
        let name = match body.get("pcName") {
            None | Some(Value::Null) => self.name.as_str(),
            Some(v) => v.as_str().context("PC 名称须为字符串")?,
        };
        ensure!(!name.trim().is_empty() && name.len() <= 512, "PC 名称无效");

        let lan_only = match body.get("lanOnly") {
            None | Some(Value::Null) => false,
            Some(v) => v.as_bool().context("lanOnly 须为布尔值")?,
        };
        let domain = if lan_only {
            String::new()
        } else {
            match body.get("tunnelDomain") {
                None => self.tunnel_domain.clone(),
                Some(Value::Null) => String::new(),
                Some(Value::String(s)) => {
                    if s.trim().is_empty() {
                        String::new()
                    } else {
                        normalize_tunnel_domain(s)?
                    }
                }
                Some(_) => bail!("Tunnel 域名须为字符串"),
            }
        };

        let token = match body.get("tunnelToken") {
            None | Some(Value::Null) => self.tunnel_token.clone(),
            Some(Value::String(s)) => {
                if s.trim().is_empty() {
                    self.tunnel_token.clone()
                } else {
                    validate_tunnel_token(s)?
                }
            }
            Some(_) => bail!("Tunnel Token 格式无效"),
        };

        let port = match body.get("tunnelPort") {
            None | Some(Value::Null) => self.tunnel_port,
            Some(v) => parse_port_field(v, 1, "Tunnel 端口须为 1-65535 的整数")?,
        };

        let direct_port = match body.get("directPort") {
            None | Some(Value::Null) => self.direct_port,
            Some(v) => parse_port_field(v, 0, "直连端口须为 0-65535 的整数")?,
        };

        let allow_cgnat_direct = match body.get("allowCgnatDirect") {
            None | Some(Value::Null) => self.allow_cgnat_direct,
            Some(v) => v.as_bool().context("allowCgnatDirect 须为布尔值")?,
        };

        let cloudflared_path = match body.get("cloudflaredPath") {
            None => self.cloudflared_path.clone(),
            Some(Value::Null) => String::new(),
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                ensure!(
                    trimmed.len() <= 4096 && !trimmed.chars().any(char::is_control),
                    "cloudflared 路径格式无效"
                );
                trimmed.to_owned()
            }
            Some(_) => bail!("cloudflared 路径须为字符串"),
        };

        if !domain.is_empty() {
            ensure!(!enabled || !token.is_empty(), "缺少 Tunnel Token");
        }

        st.write_silent(|db| {
            db.execute(
                "UPDATE remote_config
                 SET enabled=?, pc_name=?, tunnel_domain=?, tunnel_token=?, tunnel_port=?,
                     cloudflared_path=?, direct_port=?, allow_cgnat_direct=?
                 WHERE id=1",
                params![
                    enabled,
                    name,
                    domain,
                    token,
                    i64::from(port),
                    cloudflared_path,
                    i64::from(direct_port),
                    allow_cgnat_direct
                ],
            )?;
            Ok(())
        })?;
        self.enabled = enabled;
        self.name = name.to_owned();
        self.tunnel_domain = domain;
        self.tunnel_token = token;
        self.tunnel_port = port;
        self.direct_port = direct_port;
        self.allow_cgnat_direct = allow_cgnat_direct;
        self.cloudflared_path = cloudflared_path;
        Ok(())
    }

    pub(super) fn background(&mut self, st: &State, body: &Value) -> Result<()> {
        let sleep = body["preventSleep"].as_bool().context("缺少防睡眠设置")?;
        st.write_silent(|db| {
            db.execute(
                "UPDATE remote_config SET prevent_sleep=? WHERE id=1",
                [sleep],
            )?;
            Ok(())
        })?;
        self.prevent_sleep = sleep;
        Ok(())
    }

    pub(super) fn has_tunnel_token(&self) -> bool {
        !self.tunnel_token.is_empty()
    }

    pub(super) fn tunnel_token(&self) -> &str {
        &self.tunnel_token
    }

    #[cfg(test)]
    pub(super) fn set_tunnel_token(&mut self, token: impl Into<String>) {
        self.tunnel_token = token.into();
    }

    pub(super) fn tunnel_configured(&self) -> bool {
        !self.tunnel_domain.is_empty() && self.has_tunnel_token()
    }

    pub(super) fn tunnel_ws_url(&self) -> String {
        if self.tunnel_domain.is_empty() {
            String::new()
        } else {
            format!("wss://{}/ws", self.tunnel_domain)
        }
    }

    pub(super) fn origin_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.tunnel_port)
    }

    pub(super) fn direct_only_ticket(&self, role: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.identity.to_bytes())
            .expect("HMAC accepts any key length");
        mac.update(format!("avaloon-direct:{role}:{}", self.pc).as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    pub(super) fn pair_url(&self, invite: &str, ticket: &str) -> Result<String> {
        let mut link = PairLink::default();
        link.pc = self.pc.clone();
        link.url = self.tunnel_ws_url();
        link.tk = ticket.to_owned();
        link.invite = invite.to_owned();
        format_remote_link(&RemoteLink::Pair(link))
    }

    pub(super) fn default_tunnel_status(&self, online: bool) -> Value {
        let state = if online {
            TunnelStateKind::Connected
        } else {
            TunnelStateKind::Stopped
        };
        json!({
            "configured": self.tunnel_configured(),
            "state": state,
            "online": online,
            "domain": self.tunnel_domain,
            "port": self.tunnel_port,
            "originUrl": self.origin_url(),
            "activeConnections": 0,
            "error": Value::Null,
            "binary": {
                "available": false,
                "path": Value::Null,
                "version": Value::Null,
                "source": Value::Null,
                "installing": false,
                "installError": Value::Null,
            },
        })
    }

    pub(super) fn status(&self, st: &State) -> Result<Value> {
        let (devices, local_repos) = st.read(|db| {
            let devices = rows(
                db,
                "SELECT id, name, public_key AS publicKey, created_at AS createdAt,
                        last_seen_at AS lastSeenAt, kind
                 FROM remote_devices ORDER BY created_at, id",
                [],
            )?;
            let mut stmt = db.prepare_cached("SELECT root FROM listed_projects ORDER BY root")?;
            let local_repos = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((devices, local_repos))
        })?;
        Ok(json!({
            "enabled": self.enabled,
            "pcId": self.pc,
            "pcName": self.name,
            "relayUrl": self.tunnel_ws_url(),
            "hasRelaySecret": self.has_tunnel_token(),
            "tunnelDomain": self.tunnel_domain,
            "hasTunnelToken": self.has_tunnel_token(),
            "tunnelPort": self.tunnel_port,
            "directPort": self.direct_port,
            "allowCgnatDirect": self.allow_cgnat_direct,
            "cloudflaredPath": self.cloudflared_path,
            "localRepos": local_repos,
            "devices": devices,
            "preventSleep": self.prevent_sleep,
        }))
    }
}
