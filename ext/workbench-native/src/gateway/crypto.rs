use anyhow::{Context, Result, ensure};
pub(super) use workbench_protocol::{
    BinaryPayload, ClientChannel, ClientHandshake, HostChannel as Channel, HostOpening as Opening,
    PairLink, PeerCaps, SigningKey, StaticSecret, TransportCaps, decode_lower_hex as decode,
    intersect_caps, merge_cap_names, random_bytes as random, valid_id, validate_redeem_bundle,
    validate_relay_url,
};
pub(crate) use workbench_protocol::{
    DirectEndpointCandidate, MutualGrantPayload, PathSwitchFrame, PeerIntroduction,
};

pub(crate) const PEER_INTRO_MAX_AGE_SECS: u64 = 86_400;
pub(crate) const INTRO_FUTURE_SKEW_SECS: u64 = 300;

fn is_cgnat_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

pub(crate) fn validate_direct_ws_url(input: &str) -> Result<url::Url> {
    let url = workbench_protocol::validate_direct_ws_url(input)?;
    if let Some(url::Host::Ipv4(ip)) = url.host() {
        ensure!(!is_cgnat_ipv4(ip), "不支持 100.64.0.0/10 直连地址");
    }
    Ok(url)
}

pub(crate) fn build_direct_client_ws_url(
    endpoint_url: &str,
    pc: &str,
    conn: &str,
) -> Result<String> {
    validate_direct_ws_url(endpoint_url)?;
    workbench_protocol::build_direct_client_ws_url(endpoint_url, pc, conn)
}

/// Signs `intro` in-place using `workbench_protocol::sign_peer_introduction` (Ed25519).
pub(crate) fn sign_peer_introduction(
    identity: &SigningKey,
    intro: &mut PeerIntroduction,
) -> Result<()> {
    let signed = workbench_protocol::sign_peer_introduction(identity, intro.clone())?;
    intro.signature = signed.signature;
    Ok(())
}

/// Strictly verifies an Ed25519-signed [`PeerIntroduction`] against `introducer_pk_hex`
/// and real wall-clock freshness (`[now - 86400s, now + 300s]`).
pub(crate) fn verify_peer_introduction(
    introducer_pk_hex: &str,
    intro: &PeerIntroduction,
) -> Result<()> {
    let now_secs = (crate::state::now().max(0) as u64) / 1000;
    ensure!(
        intro.issued_at <= now_secs.saturating_add(INTRO_FUTURE_SKEW_SECS),
        "节点引荐时间无效"
    );
    ensure!(
        now_secs.saturating_sub(intro.issued_at) <= PEER_INTRO_MAX_AGE_SECS,
        "节点引荐已过期"
    );
    for endpoint in &intro.direct_endpoints {
        validate_direct_ws_url(endpoint)?;
    }
    workbench_protocol::verify_peer_introduction(
        introducer_pk_hex,
        intro,
        now_secs.max(intro.issued_at),
        PEER_INTRO_MAX_AGE_SECS + INTRO_FUTURE_SKEW_SECS,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PairToken {
    Link(PairLink),
    RelayShortCode {
        host: String,
        code: String,
    },
    DirectLan {
        endpoint: String,
        pc: String,
        tk: String,
        invite: String,
    },
}

impl PairToken {
    pub(crate) fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        let normalized = if let Some(rest) = trimmed.strip_prefix("avalonz1:")
            && let Some((host, code)) = rest.split_once('#')
        {
            format!(
                "avalonz1:{}#{}",
                host.trim(),
                code.trim().to_ascii_uppercase()
            )
        } else if trimmed.starts_with("avalonz1-lan://")
            && let Ok(mut uri) = url::Url::parse(trimmed)
            && uri.path() == "/"
        {
            uri.set_path("");
            uri.into()
        } else {
            trimmed.to_owned()
        };
        let parsed = workbench_protocol::parse_pair_token(&normalized)?;
        match parsed {
            workbench_protocol::PairToken::Link(link) => Ok(Self::Link(link)),
            workbench_protocol::PairToken::ShortCode { host, code } => {
                Ok(Self::RelayShortCode { host, code })
            }
            workbench_protocol::PairToken::Lan { .. } => {
                let endpoint = parsed.direct_ws_url().context("直连配对地址无效")?;
                validate_direct_ws_url(&endpoint)?;
                let workbench_protocol::PairToken::Lan { pc, tk, invite, .. } = parsed else {
                    unreachable!()
                };
                Ok(Self::DirectLan {
                    endpoint,
                    pc,
                    tk,
                    invite,
                })
            }
        }
    }

    pub(crate) fn format(&self) -> Result<String> {
        let proto_token = match self {
            Self::Link(link) => workbench_protocol::PairToken::Link(link.clone()),
            Self::RelayShortCode { host, code } => {
                workbench_protocol::PairToken::short_code(host, &code.trim().to_ascii_uppercase())?
            }
            Self::DirectLan {
                endpoint,
                pc,
                tk,
                invite,
            } => {
                validate_direct_ws_url(endpoint)?;
                workbench_protocol::PairToken::lan_from_endpoint(endpoint, pc, tk, invite)?
            }
        };
        workbench_protocol::format_pair_token(&proto_token)
    }
}
