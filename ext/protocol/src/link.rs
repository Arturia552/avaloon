//! Parsing, validation, and formatting for `workbench://` links and relay URLs.

use crate::{decode_lower_hex, valid_id, valid_short_code};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, str::FromStr};
use url::Url;

/// Maximum number of direct WebSocket endpoints advertised in one multipath frame or grant.
pub const MAX_DIRECT_ENDPOINTS: usize = 32;

/// Validated pairing route obtained from a QR code, deep link, or short-code redemption.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PairLink {
    /// Target host PC identifier.
    pub pc: String,
    /// Relay WebSocket base URL.
    pub url: String,
    /// Hex-encoded 32-byte relay client ticket.
    pub tk: String,
    /// Hex-encoded 16-byte one-time pairing invite token.
    pub invite: String,
}

impl PairLink {
    fn validate(&self) -> Result<()> {
        ensure!(valid_id(&self.pc), "无效的协议字段");
        validate_relay_url(&self.url)?;
        decode_lower_hex::<32>(&self.tk)?;
        decode_lower_hex::<16>(&self.invite)?;
        Ok(())
    }
}

/// Validated deep link targeting a repository requirement on a paired PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum NotificationLink {
    Repo {
        pc: String,
        root: String,
        req: String,
    },
}

/// Union of supported `workbench://` remote links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteLink {
    Pair(PairLink),
    Notification(NotificationLink),
}

impl RemoteLink {
    /// Converts the link to the wire JSON shape expected by TypeScript callers.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Pair(link) => json!(link),
            Self::Notification(link) => json!(link),
        }
    }

    /// Parses a [`RemoteLink`] from the TypeScript `PairLink | NotificationLink` JSON shape.
    ///
    /// # Errors
    /// Returns an error if required fields are missing or invalid.
    pub fn from_json(value: &Value) -> Result<Self> {
        let obj = value.as_object().context("无效的链接对象")?;
        let str_field = |key: &str| -> Result<String> {
            obj.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .with_context(|| format!("无效的链接字段 {key}"))
        };
        if let Some(kind) = obj.get("kind").and_then(Value::as_str) {
            let pc = str_field("pc")?;
            let valid_pc = valid_id(&pc);
            let link = match kind {
                "repo" => {
                    ensure!(obj.len() == 4, "包含未预期的链接字段");
                    Self::Notification(NotificationLink::Repo {
                        pc,
                        root: str_field("root")?,
                        req: str_field("req")?,
                    })
                }
                _ => bail!("未知的通知类型"),
            };
            ensure!(valid_pc, "无效的协议字段");
            Ok(link)
        } else {
            ensure!(obj.len() == 4, "包含未预期的链接字段");
            let link = PairLink {
                pc: str_field("pc")?,
                url: str_field("url")?,
                tk: str_field("tk")?,
                invite: str_field("invite")?,
            };
            link.validate()?;
            Ok(Self::Pair(link))
        }
    }

    /// Formats the validated JavaScript link object as a deep link.
    ///
    /// # Errors
    /// Returns an error if the object has invalid fields.
    pub fn format_json(value: &Value) -> Result<String> {
        Ok(link_url(&Self::from_json(value)?).into())
    }
}

/// Validates a relay WebSocket endpoint (`wss://<host>/ws` with no credentials, query, or fragment).
///
/// # Errors
/// Returns an error if the URL does not match the strict relay endpoint grammar.
pub fn validate_relay_url(input: &str) -> Result<Url> {
    let url = Url::parse(input).map_err(|_| anyhow!("中继地址须为 wss://域名/ws"))?;
    ensure!(
        url.scheme() == "wss"
            && url.host().is_some()
            && url.path() == "/ws"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "中继地址须为 wss://域名/ws"
    );
    Ok(url)
}

/// Validates a relay `host[:port]` string entered by the user during short-code redemption.
///
/// # Errors
/// Returns an error if the trimmed host is empty or contains invalid characters.
pub fn validate_relay_host(host: &str) -> Result<&str> {
    let trimmed = host.trim();
    let (name, port) = match trimmed.split_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (trimmed, None),
    };
    let valid_name = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    let valid_port = port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    ensure!(valid_name && valid_port, "请输入中继域名和六位短码");
    Ok(trimmed)
}

fn unique_query_params(uri: &Url) -> Result<BTreeMap<String, String>> {
    let mut query = BTreeMap::new();
    for (k, v) in uri.query_pairs() {
        ensure!(
            !v.is_empty() && !query.contains_key(k.as_ref()),
            "无效的链接字段 {k}"
        );
        query.insert(k.into_owned(), v.into_owned());
    }
    Ok(query)
}

fn take_query_param(query: &mut BTreeMap<String, String>, key: &str) -> Result<String> {
    query
        .remove(key)
        .with_context(|| format!("无效的链接字段 {key}"))
}

fn append_ws_role_query(mut url: Url, pc: &str, client_conn: Option<&str>) -> Result<Url> {
    ensure!(valid_id(pc), "无效的协议字段");
    if let Some(conn) = client_conn {
        decode_lower_hex::<16>(conn)?;
        url.query_pairs_mut()
            .append_pair("role", "client")
            .append_pair("pc", pc)
            .append_pair("conn", conn);
    } else {
        url.query_pairs_mut()
            .append_pair("role", "host")
            .append_pair("pc", pc);
    }
    Ok(url)
}

/// Parses and strictly validates a `workbench://pair` or `workbench://open` URI.
///
/// # Errors
/// Returns an error if the URI scheme, host, query fields, or field formats are invalid.
pub fn parse_remote_link(input: &str) -> Result<RemoteLink> {
    let uri = Url::parse(input).map_err(|_| anyhow!("无效的 workbench 链接"))?;
    ensure!(
        uri.scheme() == "workbench"
            && uri.username().is_empty()
            && uri.password().is_none()
            && uri.port().is_none()
            && uri.fragment().is_none()
            && uri.path().is_empty(),
        "无效的 workbench 链接"
    );
    let mut query = unique_query_params(&uri)?;
    let pc = take_query_param(&mut query, "pc")?;
    ensure!(valid_id(&pc), "无效的协议字段");
    let result = match uri.host_str() {
        Some("pair") => {
            let url = take_query_param(&mut query, "url")?;
            validate_relay_url(&url)?;
            let tk = take_query_param(&mut query, "tk")?;
            decode_lower_hex::<32>(&tk)?;
            let invite = take_query_param(&mut query, "invite")?;
            decode_lower_hex::<16>(&invite)?;
            RemoteLink::Pair(PairLink {
                pc,
                url,
                tk,
                invite,
            })
        }
        Some("open") => match take_query_param(&mut query, "kind")?.as_str() {
            "repo" => RemoteLink::Notification(NotificationLink::Repo {
                pc,
                root: take_query_param(&mut query, "root")?,
                req: take_query_param(&mut query, "req")?,
            }),
            _ => bail!("未知的通知类型"),
        },
        _ => bail!("未知的 workbench 链接"),
    };
    ensure!(query.is_empty(), "包含未预期的链接字段");
    Ok(result)
}

/// Parses a `workbench://pair` URI, rejecting notification links.
///
/// # Errors
/// Returns an error if the URI is invalid or is not a pairing link.
pub fn parse_pair_link(input: &str) -> Result<PairLink> {
    match parse_remote_link(input)? {
        RemoteLink::Pair(link) => Ok(link),
        RemoteLink::Notification(_) => bail!("请选择 PC 上的配对二维码"),
    }
}

/// Formats and round-trip validates a [`RemoteLink`] into a `workbench://` URI.
///
/// # Errors
/// Returns an error if any field violates [`parse_remote_link`] rules.
pub fn format_remote_link(link: &RemoteLink) -> Result<String> {
    let uri = link_url(link);
    parse_remote_link(uri.as_str())?;
    Ok(uri.into())
}

fn link_url(link: &RemoteLink) -> Url {
    match link {
        RemoteLink::Pair(pair) => {
            let mut u = Url::parse("workbench://pair").expect("static pair URL");
            u.query_pairs_mut()
                .append_pair("url", &pair.url)
                .append_pair("pc", &pair.pc)
                .append_pair("tk", &pair.tk)
                .append_pair("invite", &pair.invite);
            u
        }
        RemoteLink::Notification(NotificationLink::Repo { pc, root, req }) => {
            let mut u = Url::parse("workbench://open").expect("static open URL");
            u.query_pairs_mut()
                .append_pair("pc", pc)
                .append_pair("kind", "repo")
                .append_pair("root", root)
                .append_pair("req", req);
            u
        }
    }
}

/// Builds the relay WebSocket URL for a mobile client connection.
///
/// # Errors
/// Returns an error if `relay_url`, `pc`, or `conn` is invalid.
pub fn build_client_ws_url(relay_url: &str, pc: &str, conn: &str) -> Result<String> {
    Ok(append_ws_role_query(validate_relay_url(relay_url)?, pc, Some(conn))?.into())
}

/// Builds the relay WebSocket URL for the desktop host gateway.
///
/// # Errors
/// Returns an error if `relay_url` or `pc` is invalid.
pub fn build_host_ws_url(relay_url: &str, pc: &str) -> Result<Url> {
    append_ws_role_query(validate_relay_url(relay_url)?, pc, None)
}

/// Validates a relay `/pair` JSON bundle against `host` and returns a [`PairLink`].
///
/// # Errors
/// Returns an error if `host` is invalid or `bundle` does not contain exact string
/// fields `{ invite, pc, tk }` forming a valid pairing link.
pub fn validate_redeem_bundle(host: &str, bundle: &Value) -> Result<PairLink> {
    let host = validate_relay_host(host)?;
    let obj = bundle.as_object().context("中继响应无效")?;
    ensure!(obj.len() == 3, "中继响应无效");
    let field = |key: &str| -> Result<String> {
        obj.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .context("中继响应无效")
    };
    let link = PairLink {
        pc: field("pc")?,
        url: format!("wss://{host}/ws"),
        tk: field("tk")?,
        invite: field("invite")?,
    };
    link.validate().map_err(|_| anyhow!("中继响应无效"))?;
    Ok(link)
}

fn extract_authority_port<'a>(raw: &'a str, scheme_prefix: &str) -> Option<&'a str> {
    let after_scheme = raw.strip_prefix(scheme_prefix)?;
    let authority = after_scheme.split('/').next()?;
    if let Some(rest) = authority.strip_prefix('[') {
        let (_, after_bracket) = rest.split_once(']')?;
        after_bracket.strip_prefix(':')
    } else {
        authority.rsplit_once(':').map(|(_, p)| p)
    }
}

/// Validates a direct or relay WebSocket endpoint (`ws://<ip_or_host>:<port>/ws` or
/// `wss://<host>[:port]/ws` with no credentials, query, or fragment).
///
/// # Errors
/// Returns an error if the scheme, host, port, path, credentials, query, or fragment is invalid.
pub fn validate_direct_ws_url(input: &str) -> Result<Url> {
    ensure!(
        !input.is_empty() && input == input.trim(),
        "直连地址须为 ws://地址:端口/ws 或 wss://域名[:端口]/ws"
    );
    let url = Url::parse(input)
        .map_err(|_| anyhow!("直连地址须为 ws://地址:端口/ws 或 wss://域名[:端口]/ws"))?;
    ensure!(
        url.host().is_some()
            && url.path() == "/ws"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.port() != Some(0),
        "直连地址须为 ws://地址:端口/ws 或 wss://域名[:端口]/ws"
    );
    match url.scheme() {
        "ws" => {
            let port_ok = extract_authority_port(input, "ws://")
                .and_then(|p| p.parse::<u16>().ok())
                .is_some_and(|p| p > 0);
            ensure!(port_ok, "直连 ws:// 地址必须包含有效端口");
        }
        "wss" => {
            if let Some(raw_port) = extract_authority_port(input, "wss://") {
                ensure!(
                    raw_port.parse::<u16>().is_ok_and(|p| p > 0),
                    "直连 wss:// 地址端口无效"
                );
            }
        }
        _ => bail!("直连地址须为 ws://地址:端口/ws 或 wss://域名[:端口]/ws"),
    }
    Ok(url)
}

/// Builds a client WebSocket URL (`?role=client&pc=<pc>&conn=<conn>`) for a direct `ws://` or `wss://` endpoint.
///
/// # Errors
/// Returns an error if `endpoint_url`, `pc`, or `conn` is invalid.
pub fn build_direct_client_ws_url(endpoint_url: &str, pc: &str, conn: &str) -> Result<String> {
    Ok(append_ws_role_query(validate_direct_ws_url(endpoint_url)?, pc, Some(conn))?.into())
}

/// Builds a host WebSocket URL (`?role=host&pc=<pc>`) for a direct `ws://` or `wss://` endpoint.
///
/// # Errors
/// Returns an error if `endpoint_url` or `pc` is invalid.
pub fn build_direct_host_ws_url(endpoint_url: &str, pc: &str) -> Result<Url> {
    append_ws_role_query(validate_direct_ws_url(endpoint_url)?, pc, None)
}

/// Unified single-string pairing token supporting relay deep links, short codes, and direct LAN pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairToken {
    /// Full `workbench://pair?...` URI carrying redeemed relay credentials.
    Link(PairLink),
    /// Compact relay short-code token (`avalonz1:<relay_host[:port]>#<6char_code>`).
    ShortCode { host: String, code: String },
    /// Direct LAN pairing token (`avalonz1-lan://<ip_or_host>:<port>?pc=<pc>&tk=<tk>&invite=<invite>`).
    Lan {
        host: String,
        port: u16,
        pc: String,
        tk: String,
        invite: String,
    },
}

impl PairToken {
    /// Constructs and validates a compact relay short-code token.
    ///
    /// # Errors
    /// Returns an error if `host` or `code` is malformed.
    pub fn short_code(host: &str, code: &str) -> Result<Self> {
        let token = Self::ShortCode {
            host: host.trim().to_owned(),
            code: code.trim().to_owned(),
        };
        token.validate()?;
        Ok(token)
    }

    /// Constructs and validates a direct LAN pairing token from a `ws://<ip_or_host>:<port>/ws` endpoint URL.
    ///
    /// # Errors
    /// Returns an error if `endpoint_url` is not a `ws://` direct endpoint or `pc`, `tk`, or `invite` is invalid.
    pub fn lan_from_endpoint(endpoint_url: &str, pc: &str, tk: &str, invite: &str) -> Result<Self> {
        let url = validate_direct_ws_url(endpoint_url)?;
        ensure!(url.scheme() == "ws", "局域网配对令牌须使用 ws:// 直连地址");
        let host = url.host_str().context("直连地址缺少主机")?.to_owned();
        let port = url
            .port_or_known_default()
            .filter(|&p| p > 0)
            .context("直连地址缺少端口")?;
        let token = Self::Lan {
            host,
            port,
            pc: pc.to_owned(),
            tk: tk.to_owned(),
            invite: invite.to_owned(),
        };
        token.validate()?;
        Ok(token)
    }

    /// Returns the canonical `ws://<ip_or_host>:<port>/ws` endpoint URL when `self` is [`PairToken::Lan`].
    #[must_use]
    pub fn direct_ws_url(&self) -> Option<String> {
        match self {
            Self::Lan { host, port, .. } => Some(format!("ws://{host}:{port}/ws")),
            Self::Link(_) | Self::ShortCode { .. } => None,
        }
    }

    /// Validates all fields of the pairing token.
    ///
    /// # Errors
    /// Returns an error if any field violates protocol format rules.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Link(link) => link.validate(),
            Self::ShortCode { host, code } => {
                ensure!(!host.is_empty() && host == host.trim(), "无效的中继地址");
                validate_relay_host(host)?;
                if let Some((_, port_str)) = host.split_once(':') {
                    ensure!(
                        port_str.parse::<u16>().is_ok_and(|p| p > 0),
                        "无效的中继端口"
                    );
                }
                ensure!(valid_short_code(code), "无效的六位配对短码");
                Ok(())
            }
            Self::Lan {
                host,
                port,
                pc,
                tk,
                invite,
            } => {
                ensure!(*port > 0, "无效的局域网直连端口");
                let ws_url = format!("ws://{host}:{port}/ws");
                validate_direct_ws_url(&ws_url)?;
                ensure!(valid_id(pc), "无效的协议字段");
                decode_lower_hex::<32>(tk)?;
                decode_lower_hex::<16>(invite)?;
                Ok(())
            }
        }
    }

    /// Parses a single-string pairing token (`workbench://pair?...`, `avalonz1:<host>#<code>`,
    /// or `avalonz1-lan://<host>:<port>?pc=<pc>&tk=<tk>&invite=<invite>`).
    ///
    /// # Errors
    /// Returns an error if the token does not match any supported format or fails validation.
    pub fn parse(input: &str) -> Result<Self> {
        parse_pair_token(input)
    }

    /// Formats and round-trip validates the pairing token into its canonical single-string form.
    ///
    /// # Errors
    /// Returns an error if any field is invalid.
    pub fn format(&self) -> Result<String> {
        format_pair_token(self)
    }
}

impl FromStr for PairToken {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        parse_pair_token(s)
    }
}

/// Parses and validates a single-string [`PairToken`].
///
/// # Errors
/// Returns an error if the string is empty, unrecognized, or has invalid fields.
pub fn parse_pair_token(input: &str) -> Result<PairToken> {
    let trimmed = input.trim();
    ensure!(!trimmed.is_empty(), "配对口令不能为空");
    if trimmed.starts_with("workbench://") {
        return Ok(PairToken::Link(parse_pair_link(trimmed)?));
    }
    if let Some(rest) = trimmed.strip_prefix("avalonz1:") {
        let (host, code) = rest.split_once('#').context("无效的 avalonz1 配对口令")?;
        let token = PairToken::ShortCode {
            host: host.to_owned(),
            code: code.to_owned(),
        };
        token.validate()?;
        return Ok(token);
    }
    if trimmed.starts_with("avalonz1-lan://") {
        let uri = Url::parse(trimmed).map_err(|_| anyhow!("无效的局域网配对口令"))?;
        ensure!(
            uri.scheme() == "avalonz1-lan"
                && uri.username().is_empty()
                && uri.password().is_none()
                && uri.fragment().is_none()
                && uri.path().is_empty(),
            "无效的局域网配对口令"
        );
        let host = uri
            .host_str()
            .filter(|h| !h.is_empty())
            .context("局域网配对口令缺少主机地址")?
            .to_owned();
        let port = uri
            .port()
            .filter(|&p| p > 0)
            .context("局域网配对口令缺少有效端口")?;
        let mut query = unique_query_params(&uri)?;
        let pc = take_query_param(&mut query, "pc")?;
        let tk = take_query_param(&mut query, "tk")?;
        let invite = take_query_param(&mut query, "invite")?;
        ensure!(query.is_empty(), "包含未预期的链接字段");
        let token = PairToken::Lan {
            host,
            port,
            pc,
            tk,
            invite,
        };
        token.validate()?;
        return Ok(token);
    }
    bail!("无法识别的配对口令格式")
}

/// Formats and round-trip validates a [`PairToken`] into its canonical string representation.
///
/// # Errors
/// Returns an error if any field in `token` fails validation.
pub fn format_pair_token(token: &PairToken) -> Result<String> {
    token.validate()?;
    let formatted = match token {
        PairToken::Link(link) => format_remote_link(&RemoteLink::Pair(link.clone()))?,
        PairToken::ShortCode { host, code } => format!("avalonz1:{host}#{code}"),
        PairToken::Lan {
            host,
            port,
            pc,
            tk,
            invite,
        } => format!("avalonz1-lan://{host}:{port}?pc={pc}&tk={tk}&invite={invite}"),
    };
    ensure!(
        &parse_pair_token(&formatted)? == token,
        "配对口令往返校验失败"
    );
    Ok(formatted)
}

/// Candidate direct WebSocket endpoint advertised for multipath probing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DirectEndpointCandidate {
    /// Direct WebSocket endpoint URL (`ws://` or `wss://`).
    pub url: String,
    /// Candidate preference weight; higher values are probed first (with URL tie-breaking).
    pub priority: u8,
}

impl DirectEndpointCandidate {
    /// Constructs and validates a direct endpoint candidate.
    ///
    /// # Errors
    /// Returns an error if `url` is not a valid direct WebSocket endpoint.
    pub fn new(url: String, priority: u8) -> Result<Self> {
        let candidate = Self { url, priority };
        candidate.validate()?;
        Ok(candidate)
    }

    /// Validates that `url` conforms to [`validate_direct_ws_url`].
    ///
    /// # Errors
    /// Returns an error if `url` is malformed.
    pub fn validate(&self) -> Result<()> {
        validate_direct_ws_url(&self.url)?;
        Ok(())
    }
}

/// Returns validated direct endpoint candidates ordered by descending `priority` (breaking ties by
/// ascending `url`) and deduplicated by `url` (retaining the highest priority entry).
///
/// # Errors
/// Returns an error if `candidates.len() > MAX_DIRECT_ENDPOINTS` or any candidate URL is invalid.
pub fn sort_direct_candidates(
    candidates: &[DirectEndpointCandidate],
) -> Result<Vec<DirectEndpointCandidate>> {
    ensure!(
        candidates.len() <= MAX_DIRECT_ENDPOINTS,
        "直连候选地址数量超出上限"
    );
    for candidate in candidates {
        candidate.validate()?;
    }
    let mut best_by_url = BTreeMap::<&str, u8>::new();
    for candidate in candidates {
        best_by_url
            .entry(candidate.url.as_str())
            .and_modify(|prio| *prio = (*prio).max(candidate.priority))
            .or_insert(candidate.priority);
    }
    let mut ordered: Vec<DirectEndpointCandidate> = best_by_url
        .into_iter()
        .map(|(url, priority)| DirectEndpointCandidate {
            url: url.to_owned(),
            priority,
        })
        .collect();
    ordered.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.url.cmp(&b.url)));
    Ok(ordered)
}

/// Encrypted multipath control frame advertising a path generation and candidate direct endpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PathSwitchFrame {
    /// Monotonic multipath generation counter.
    pub generation: u64,
    /// Candidate direct WebSocket endpoints advertised for this generation.
    pub endpoints: Vec<DirectEndpointCandidate>,
}

impl PathSwitchFrame {
    /// Validates candidate count and every endpoint URL in this frame.
    ///
    /// # Errors
    /// Returns an error if `endpoints` exceeds [`MAX_DIRECT_ENDPOINTS`] or contains an invalid URL.
    pub fn validate(&self) -> Result<()> {
        sort_direct_candidates(&self.endpoints).map(|_| ())
    }

    /// Validates and returns deduplicated candidates ordered from highest to lowest `priority`.
    ///
    /// # Errors
    /// Returns an error if validation fails.
    pub fn ordered_endpoints(&self) -> Result<Vec<DirectEndpointCandidate>> {
        sort_direct_candidates(&self.endpoints)
    }

    /// Validates and serializes this frame as a `{"kind": "path_switch", ...}` control JSON object.
    ///
    /// # Errors
    /// Returns an error if validation fails.
    pub fn to_message(&self) -> Result<Value> {
        self.validate()?;
        Ok(json!({
            "kind": "path_switch",
            "generation": self.generation,
            "endpoints": self.endpoints,
        }))
    }

    /// Parses and validates a `{"kind": "path_switch", ...}` control JSON object.
    ///
    /// # Errors
    /// Returns an error if `kind` is not `"path_switch"`, fields are malformed, or candidate validation fails.
    pub fn from_message(value: &Value) -> Result<Self> {
        ensure!(
            value.get("kind").and_then(Value::as_str) == Some("path_switch"),
            "无效的路径切换消息"
        );
        let frame: Self =
            serde_json::from_value(value.clone()).map_err(|_| anyhow!("无效的路径切换消息"))?;
        frame.validate()?;
        Ok(frame)
    }
}
