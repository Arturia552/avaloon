//! Client-side authorization state machine and transport capability negotiation.

use crate::{
    CAP_BIDIR, CAP_BINARY, CAP_DEFLATE, CAP_MULTIPATH, CAP_MUX, CAP_NOTICE, CAP_PEER_V2,
};
use anyhow::{Result, bail};
use serde_json::Value;

/// Negotiated transport capabilities for an authenticated session.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct TransportCaps {
    /// Bidirectional binary frame routing support (`bin`).
    pub binary: bool,
    /// Pre-encryption raw deflate compression support (`deflate`).
    pub deflate: bool,
    /// Encrypted session notice delivery and ack support (`notice`).
    pub notice: bool,
}

impl TransportCaps {
    /// Returns an empty capability set (legacy uncompressed text frames).
    #[must_use]
    pub const fn none() -> Self {
        Self {
            binary: false,
            deflate: false,
            notice: false,
        }
    }

    /// Returns a capability set with all current protocol capabilities enabled.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            binary: true,
            deflate: true,
            notice: true,
        }
    }

    /// Returns the intersection of `self` and `other`.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self {
            binary: self.binary && other.binary,
            deflate: self.deflate && other.deflate,
            notice: self.notice && other.notice,
        }
    }

    /// Parses an optional `"caps"` array field from a JSON object (`client_proof`, `pair_ok`, `auth_ok`).
    #[must_use]
    pub fn from_json(msg: &Value) -> Self {
        Self::from_caps_value(msg.get("caps"))
    }

    /// Parses an optional JSON array of capability token strings, ignoring unknown tokens.
    #[must_use]
    pub fn from_caps_value(value: Option<&Value>) -> Self {
        let Some(items) = value.and_then(Value::as_array) else {
            return Self::none();
        };
        Self::from_cap_names(items.iter().filter_map(Value::as_str))
    }

    /// Parses an iterator of capability token strings, ignoring unknown tokens.
    #[must_use]
    pub fn from_cap_names<'a, I>(names: I) -> Self
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut caps = Self::none();
        for name in names {
            match name {
                CAP_BINARY => caps.binary = true,
                CAP_DEFLATE => caps.deflate = true,
                CAP_NOTICE => caps.notice = true,
                _ => {}
            }
        }
        caps
    }

    /// Serializes enabled capabilities into canonical protocol token names.
    #[must_use]
    pub fn to_cap_names(self) -> Vec<&'static str> {
        let mut names = Vec::with_capacity(3);
        if self.binary {
            names.push(CAP_BINARY);
        }
        if self.deflate {
            names.push(CAP_DEFLATE);
        }
        if self.notice {
            names.push(CAP_NOTICE);
        }
        names
    }

    /// Returns `true` when no optional transport capabilities are enabled.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.binary && !self.deflate && !self.notice
    }
}

/// Computes the negotiated intersection of two transport capability sets.
#[must_use]
pub const fn intersect_caps(local: TransportCaps, remote: TransportCaps) -> TransportCaps {
    local.intersect(remote)
}

/// Negotiated `avaloon/2` peer-to-peer capabilities (`mp`, `mux`, `pv2`, `bidir`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct PeerCaps {
    /// Adaptive multipath handover support (`mp`).
    pub multipath: bool,
    /// Three-tier priority frame multiplexing support (`mux`).
    pub mux: bool,
    /// Multi-PC peer collaboration v2 support (`pv2`).
    pub peer_v2: bool,
    /// Single-connection bidirectional RPC and event multiplexing support (`bidir`).
    pub bidir: bool,
}

impl PeerCaps {
    /// Returns an empty `avaloon/2` peer capability set (default when tokens are absent).
    #[must_use]
    pub const fn none() -> Self {
        Self {
            multipath: false,
            mux: false,
            peer_v2: false,
            bidir: false,
        }
    }

    /// Returns an `avaloon/2` capability set with multipath, mux, peer_v2, and bidir enabled.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            multipath: true,
            mux: true,
            peer_v2: true,
            bidir: true,
        }
    }

    /// Returns the intersection of `self` and `other`.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self {
            multipath: self.multipath && other.multipath,
            mux: self.mux && other.mux,
            peer_v2: self.peer_v2 && other.peer_v2,
            bidir: self.bidir && other.bidir,
        }
    }

    /// Parses an optional `"caps"` array field from a JSON object (`client_proof`, `pair_ok`, `auth_ok`).
    #[must_use]
    pub fn from_json(msg: &Value) -> Self {
        Self::from_caps_value(msg.get("caps"))
    }

    /// Parses an optional JSON array of capability token strings, ignoring unknown tokens.
    #[must_use]
    pub fn from_caps_value(value: Option<&Value>) -> Self {
        let Some(items) = value.and_then(Value::as_array) else {
            return Self::none();
        };
        Self::from_cap_names(items.iter().filter_map(Value::as_str))
    }

    /// Parses an iterator of capability token strings, ignoring unknown tokens.
    #[must_use]
    pub fn from_cap_names<'a, I>(names: I) -> Self
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut caps = Self::none();
        for name in names {
            match name {
                CAP_MULTIPATH => caps.multipath = true,
                CAP_MUX => caps.mux = true,
                CAP_PEER_V2 => caps.peer_v2 = true,
                CAP_BIDIR => caps.bidir = true,
                _ => {}
            }
        }
        caps
    }

    /// Serializes enabled `avaloon/2` peer capabilities into canonical protocol token names.
    #[must_use]
    pub fn to_cap_names(self) -> Vec<&'static str> {
        let mut names = Vec::with_capacity(4);
        if self.multipath {
            names.push(CAP_MULTIPATH);
        }
        if self.mux {
            names.push(CAP_MUX);
        }
        if self.peer_v2 {
            names.push(CAP_PEER_V2);
        }
        if self.bidir {
            names.push(CAP_BIDIR);
        }
        names
    }

    /// Returns `true` when no `avaloon/2` peer capabilities are enabled.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.multipath && !self.mux && !self.peer_v2 && !self.bidir
    }
}

/// Computes the negotiated intersection of two `avaloon/2` peer capability sets.
#[must_use]
pub const fn intersect_peer_caps(local: PeerCaps, remote: PeerCaps) -> PeerCaps {
    local.intersect(remote)
}

/// Merges `avaloon/1` transport capabilities and `avaloon/2` peer capabilities into one wire `"caps"` array.
#[must_use]
pub fn merge_cap_names(transport: TransportCaps, peer: PeerCaps) -> Vec<&'static str> {
    let mut names = Vec::with_capacity(7);
    names.extend(transport.to_cap_names());
    names.extend(peer.to_cap_names());
    names
}

/// Parses both `avaloon/1` [`TransportCaps`] and `avaloon/2` [`PeerCaps`] from a JSON message's `"caps"` field.
#[must_use]
pub fn parse_combined_caps(msg: &Value) -> (TransportCaps, PeerCaps) {
    let Some(items) = msg.get("caps").and_then(Value::as_array) else {
        return (TransportCaps::none(), PeerCaps::none());
    };
    parse_combined_cap_names(items.iter().filter_map(Value::as_str))
}

/// Parses both `avaloon/1` [`TransportCaps`] and `avaloon/2` [`PeerCaps`] from capability token strings.
#[must_use]
pub fn parse_combined_cap_names<'a, I>(names: I) -> (TransportCaps, PeerCaps)
where
    I: IntoIterator<Item = &'a str>,
{
    let mut transport = TransportCaps::none();
    let mut peer = PeerCaps::none();
    for name in names {
        match name {
            CAP_BINARY => transport.binary = true,
            CAP_DEFLATE => transport.deflate = true,
            CAP_NOTICE => transport.notice = true,
            CAP_MULTIPATH => peer.multipath = true,
            CAP_MUX => peer.mux = true,
            CAP_PEER_V2 => peer.peer_v2 = true,
            CAP_BIDIR => peer.bidir = true,
            _ => {}
        }
    }
    (transport, peer)
}

/// Whether the connection is establishing a new pairing or authenticating an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Pair,
    Auth,
}

impl AuthMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pair => "pair",
            Self::Auth => "auth",
        }
    }
}

/// Current phase of the client authorization handshake after `client_proof` is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPhase {
    Proof,
    Pending,
    Online,
    Ended,
}

/// Result of accepting a valid post-handshake control message from the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    /// Host acknowledged the pairing request and is waiting for user approval.
    Pending,
    /// Host authorized the session (`pc_name` is optional for older hosts during auth).
    Online {
        pc_name: Option<String>,
        caps: TransportCaps,
    },
}

/// Tracks valid post-handshake authorization transitions for a mobile client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationState {
    mode: AuthMode,
    phase: AuthPhase,
    local_caps: TransportCaps,
}

impl AuthorizationState {
    /// Starts a new authorization state machine in [`AuthPhase::Proof`].
    #[must_use]
    pub fn new(mode: AuthMode) -> Self {
        Self::with_caps(mode, TransportCaps::all())
    }

    /// Starts a new authorization state machine intersecting host capabilities with `local_caps`.
    #[must_use]
    pub fn with_caps(mode: AuthMode, local_caps: TransportCaps) -> Self {
        Self {
            mode,
            phase: AuthPhase::Proof,
            local_caps,
        }
    }

    /// Returns the current authorization phase.
    #[must_use]
    pub fn phase(&self) -> AuthPhase {
        self.phase
    }

    /// Validates and applies an encrypted session-control message from the host.
    ///
    /// # Errors
    /// Moves the state machine to [`AuthPhase::Ended`] and returns an error if the
    /// message is rejected, expired, or invalid for the current phase.
    pub fn accept(&mut self, msg: &Value) -> Result<AuthOutcome> {
        let kind = msg.get("kind").and_then(Value::as_str).unwrap_or("");
        if self.phase == AuthPhase::Proof && self.mode == AuthMode::Pair && kind == "pair_pending" {
            self.phase = AuthPhase::Pending;
            return Ok(AuthOutcome::Pending);
        }
        if self.phase == AuthPhase::Pending
            && self.mode == AuthMode::Pair
            && kind == "pair_ok"
            && let Some(pc_name) = msg
                .get("pc_name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            self.phase = AuthPhase::Online;
            return Ok(AuthOutcome::Online {
                pc_name: Some(pc_name.to_owned()),
                caps: self.local_caps.intersect(TransportCaps::from_json(msg)),
            });
        }
        if self.phase == AuthPhase::Proof && self.mode == AuthMode::Auth && kind == "auth_ok" {
            self.phase = AuthPhase::Online;
            return Ok(AuthOutcome::Online {
                pc_name: msg
                    .get("pc_name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned),
                caps: self.local_caps.intersect(TransportCaps::from_json(msg)),
            });
        }
        let awaiting = matches!(self.phase, AuthPhase::Proof | AuthPhase::Pending);
        self.phase = AuthPhase::Ended;
        if self.mode == AuthMode::Auth && awaiting && kind == "auth_end" {
            bail!("设备尚未授权或授权已失效");
        }
        if self.mode == AuthMode::Pair && awaiting && kind == "pair_end" {
            match msg.get("reason").and_then(Value::as_str) {
                Some("expired") => bail!("配对邀请已过期"),
                Some("rejected") => bail!("PC 已拒绝配对"),
                _ => {}
            }
        }
        bail!("授权消息与当前连接状态不符")
    }
}
