use anyhow::{Context, Result, ensure};
pub(super) use avaloon_protocol::{
    BinaryPayload, ClientChannel, ClientHandshake, HostChannel as Channel, HostOpening as Opening,
    PairLink, PeerCaps, SigningKey, StaticSecret, TransportCaps, decode_lower_hex as decode,
    intersect_caps, merge_cap_names, random_bytes as random, valid_id, validate_redeem_bundle,
    validate_relay_url,
};
pub(crate) use avaloon_protocol::{
    DirectEndpointCandidate, MutualGrantPayload, PathSwitchFrame, PeerIntroduction,
};

pub(crate) const PEER_INTRO_MAX_AGE_SECS: u64 = 86_400;
pub(crate) const INTRO_FUTURE_SKEW_SECS: u64 = 300;

pub(crate) fn is_cgnat_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

pub(crate) fn is_cgnat_direct_url(input: &str) -> bool {
    url::Url::parse(input)
        .ok()
        .is_some_and(|u| matches!(u.host(), Some(url::Host::Ipv4(ip)) if is_cgnat_ipv4(ip)))
}

pub(crate) fn validate_direct_ws_url(input: &str) -> Result<url::Url> {
    avaloon_protocol::validate_direct_ws_url(input)
}

pub(crate) fn build_direct_client_ws_url(
    endpoint_url: &str,
    pc: &str,
    conn: &str,
) -> Result<String> {
    validate_direct_ws_url(endpoint_url)?;
    avaloon_protocol::build_direct_client_ws_url(endpoint_url, pc, conn)
}

/// Signs `intro` in-place using `avaloon_protocol::sign_peer_introduction` (Ed25519).
pub(crate) fn sign_peer_introduction(
    identity: &SigningKey,
    intro: &mut PeerIntroduction,
) -> Result<()> {
    let signed = avaloon_protocol::sign_peer_introduction(identity, intro.clone())?;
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
    avaloon_protocol::verify_peer_introduction(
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
        let normalized = if let Some(rest) = trimmed.strip_prefix("avaloon1:")
            && let Some((host, code)) = rest.split_once('#')
        {
            format!(
                "avaloon1:{}#{}",
                host.trim(),
                code.trim().to_ascii_uppercase()
            )
        } else if trimmed.starts_with("avaloon1-lan://")
            && let Ok(mut uri) = url::Url::parse(trimmed)
            && uri.path() == "/"
        {
            uri.set_path("");
            uri.into()
        } else {
            trimmed.to_owned()
        };
        let parsed = avaloon_protocol::parse_pair_token(&normalized)?;
        match parsed {
            avaloon_protocol::PairToken::Link(link) => Ok(Self::Link(link)),
            avaloon_protocol::PairToken::ShortCode { host, code } => {
                Ok(Self::RelayShortCode { host, code })
            }
            avaloon_protocol::PairToken::Lan { .. } => {
                let endpoint = parsed.direct_ws_url().context("直连配对地址无效")?;
                validate_direct_ws_url(&endpoint)?;
                let avaloon_protocol::PairToken::Lan { pc, tk, invite, .. } = parsed else {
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
            Self::Link(link) => avaloon_protocol::PairToken::Link(link.clone()),
            Self::RelayShortCode { host, code } => {
                avaloon_protocol::PairToken::short_code(host, &code.trim().to_ascii_uppercase())?
            }
            Self::DirectLan {
                endpoint,
                pc,
                tk,
                invite,
            } => {
                validate_direct_ws_url(endpoint)?;
                avaloon_protocol::PairToken::lan_from_endpoint(endpoint, pc, tk, invite)?
            }
        };
        avaloon_protocol::format_pair_token(&proto_token)
    }
}
