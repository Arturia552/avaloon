//! Paired workspace connection policy. Pure Rust state machine driven by `NativeRemoteClient`.

use crate::lan_discovery::LanDiscoveredPeer;
use ConnectionEventKind as Kind;
use nsh_core::platform::NetworkKind;
use std::collections::VecDeque;

const HEARTBEAT_MS: u64 = avaloon_protocol::WORKSPACE_HEARTBEAT_SECS * 1_000;
const DISCONNECT_MS: u64 = avaloon_protocol::WORKSPACE_DISCONNECT_SECS * 1_000;
const RELAY_HANDSHAKE_MS: u64 = avaloon_protocol::DISCONNECT_SECS * 1_000;
const PROBE_MS: u64 = 10_000;
const SUSPEND_DRIFT_MS: u64 = 5_000;
const DIRECT_TIMEOUT_MS: u64 = 2_500;
const DIRECT_RETRY_MS: u64 = 15_000;
const STABLE_MS: u64 = 10_000;
const BACKOFF_MS: [u64; 4] = [1_000, 2_000, 5_000, 10_000];
const BACKGROUND_MS: u64 = 20_000;
const TERMINAL_BACKGROUND_MS: u64 = 300_000;

pub(crate) fn now() -> u64 {
    nsh_core::time::unix_ms().round() as u64
}

/// Target direct endpoints and optional relay URL for a paired workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConnectionRoutes {
    pub(crate) pc: String,
    pub(crate) host_pk: String,
    pub(crate) direct_endpoints: Vec<String>,
    pub(crate) relay_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConnectionContext {
    pub(crate) active: bool,
    pub(crate) online: bool,
    pub(crate) network_kind: String,
    pub(crate) keep_alive: bool,
    pub(crate) terminal_keep_alive: bool,
    /// Send only for an external binding replacement, including renewed credentials.
    pub(crate) routes: Option<ConnectionRoutes>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectionEventKind {
    Discover,
    Dial,
    Close,
    Ping,
    Presence,
    Connecting,
    Reconnecting,
    Online,
    Offline,
    Error,
    Background,
    Resume,
}

/// dial and online carry mode/url. Return discovered peers for discover, including [] on failure.
/// ping triggers chunk expiry and a ping envelope. Only online promotes a transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConnectionEvent {
    pub(crate) kind: Kind,
    /// Unique discovery or transport id within this instance. Zero denotes a workspace event.
    pub(crate) generation: u32,
    pub(crate) mode: Option<ConnectionMode>,
    pub(crate) url: Option<String>,
    pub(crate) active: Option<bool>,
    pub(crate) code: Option<String>,
    pub(crate) message: Option<String>,
}

impl ConnectionEvent {
    fn new(kind: Kind, generation: u32) -> Self {
        Self {
            kind,
            generation,
            mode: None,
            url: None,
            active: None,
            code: None,
            message: None,
        }
    }

    fn presence(generation: u32, active: bool) -> Self {
        Self {
            active: Some(active),
            ..Self::new(Kind::Presence, generation)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectionMode {
    Direct,
    Relay,
}

enum Phase {
    Dialing,
    Open,
    Waiting(ConnectionRoutes),
    Active,
}

struct Link {
    generation: u32,
    mode: ConnectionMode,
    url: String,
    phase: Phase,
    handshake_until: u64,
    ping_at: u64,
    silent_until: u64,
    probing: bool,
}

impl Link {
    fn route_event(&self, kind: Kind) -> ConnectionEvent {
        ConnectionEvent {
            mode: Some(self.mode),
            url: Some(self.url.clone()),
            ..ConnectionEvent::new(kind, self.generation)
        }
    }

    fn deadline(&self) -> u64 {
        match self.phase {
            Phase::Dialing => self.handshake_until,
            Phase::Open => self.handshake_until.min(self.ping_at),
            Phase::Waiting(_) | Phase::Active if !self.probing => {
                (self.silent_until - PROBE_MS).min(self.ping_at)
            }
            Phase::Waiting(_) | Phase::Active => self.silent_until,
        }
    }

    fn handshake_expired(&self, now: u64) -> bool {
        matches!(self.phase, Phase::Dialing | Phase::Open) && now >= self.handshake_until
    }

    fn waiting_expired(&self, now: u64) -> bool {
        matches!(self.phase, Phase::Waiting(_)) && self.silent_until <= now
    }

    fn received(&mut self, now: u64) {
        if self.waiting_expired(now) {
            return;
        }
        self.silent_until = now + DISCONNECT_MS;
        self.probing = false;
    }

    fn ping(&mut self, now: u64) -> ConnectionEvent {
        self.ping_at = now + HEARTBEAT_MS;
        ConnectionEvent::new(Kind::Ping, self.generation)
    }

    fn probe(&mut self, now: u64, events: &mut Vec<ConnectionEvent>) {
        if self.probing || self.waiting_expired(now) {
            return;
        }
        self.probing = true;
        // Only a suspended active socket can get one fresh window past its deadline.
        self.silent_until = if now >= self.silent_until {
            now + PROBE_MS
        } else {
            self.silent_until.min(now + PROBE_MS)
        };
        events.push(self.ping(now));
    }
}

#[derive(Default)]
struct Attempt {
    discovery: Option<(u32, u64)>,
    endpoints: VecDeque<String>,
    tried: Vec<String>,
    access_error: Option<ConnectionEvent>,
}

#[derive(Clone, Copy)]
enum Retry {
    Connect,
    Relay,
}

/// One paired workspace multipath connection state machine.
pub(crate) struct NativeConnection {
    routes: ConnectionRoutes,
    generation: u32,
    links: Vec<Link>,
    attempt: Attempt,
    retry: Option<(Retry, u64)>,
    failures: usize,
    stable_at: Option<u64>,
    rejected: bool,
    busy: bool,
    network: Option<(bool, NetworkKind)>,
    background_since: Option<u64>,
    background_until: Option<u64>,
    keep_alive: bool,
    closed: bool,
    events: Vec<ConnectionEvent>,
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<NativeConnection>();
};

impl NativeConnection {
    pub(crate) fn new(routes: ConnectionRoutes) -> Self {
        Self {
            routes,
            generation: 0,
            links: Vec::new(),
            attempt: Attempt::default(),
            retry: None,
            failures: 0,
            stable_at: None,
            rejected: false,
            busy: false,
            network: None,
            background_since: None,
            background_until: None,
            keep_alive: false,
            closed: false,
            events: Vec::new(),
        }
    }

    /// Supply the initial snapshot and subsequent lifecycle, network and keep-alive changes.
    pub(crate) fn update(&mut self, context: ConnectionContext) -> Vec<ConnectionEvent> {
        if self.closed {
            return vec![];
        }
        let now = now();
        let could_connect = self.can_connect();
        let updated = context.routes.is_some();
        let mut identity_changed = false;
        if let Some(routes) = context.routes {
            identity_changed = !self.same_identity(&routes);
            self.routes = routes;
            self.rejected = false;
        }
        let kind = NetworkKind::parse(&context.network_kind).unwrap_or_default();
        let network = (context.online, kind);
        let changed = self.network != Some(network);
        let initialized = self.network.replace(network).is_some();
        let entering = !context.active && self.background_since.is_none();
        let resume = context.active && self.background_since.is_some();
        self.keep_alive = context.keep_alive;
        if context.active {
            self.background_since = None;
        } else {
            self.background_since.get_or_insert(now);
            if entering && initialized {
                self.events.push(ConnectionEvent::new(Kind::Background, 0));
            }
        }

        let expired = self.background_until.take().is_some_and(|at| at <= now);
        let reset = changed || identity_changed || (updated && self.active().is_none());
        let grace_only = !context.active && !self.keep_alive;
        let dialing =
            self.active().is_none() && (!self.links.is_empty() || self.attempt.discovery.is_some());
        if reset || expired || grace_only || (entering && self.active().is_some()) {
            self.cancel_attempt();
        }
        if !context.online {
            if changed {
                self.offline("network_offline");
            }
            return self.finish();
        }
        if identity_changed {
            self.offline("binding_changed");
        } else if expired {
            self.offline("background_timeout");
        } else if grace_only && let Some(since) = self.background_since {
            if self.active().is_some() {
                let grace = if context.terminal_keep_alive {
                    TERMINAL_BACKGROUND_MS
                } else {
                    BACKGROUND_MS
                };
                if since + grace <= now {
                    self.offline("background_timeout");
                } else {
                    self.background_until = Some(since + grace);
                }
            } else if dialing || !initialized {
                self.offline("background");
            }
        }

        if let Some(link) = self
            .links
            .iter_mut()
            .find(|l| matches!(l.phase, Phase::Active))
        {
            if changed || (resume && now + PROBE_MS >= link.silent_until) {
                link.probe(now, &mut self.events);
            } else if resume && link.ping_at <= now {
                self.events.push(link.ping(now));
            }
            if entering || resume {
                self.events
                    .push(ConnectionEvent::presence(link.generation, context.active));
            }
            if resume {
                self.events
                    .push(ConnectionEvent::new(Kind::Resume, link.generation));
            }
        }
        if self.can_connect() && (reset || resume || !could_connect) {
            self.failures = 0;
            self.connect(now, false);
        }
        self.finish()
    }

    pub(crate) fn discovered(
        &mut self,
        generation: u32,
        peers: Vec<LanDiscoveredPeer>,
    ) -> Vec<ConnectionEvent> {
        let Some((id, deadline)) = self.attempt.discovery else {
            return vec![];
        };
        if id != generation {
            return vec![];
        }
        let now = now();
        self.attempt.discovery = None;
        if now < deadline
            && let Some(peer) = peers.into_iter().find(|p| {
                p.pc_id == self.routes.pc
                    && p.pk_fingerprint.len() == 16
                    && self.routes.host_pk.starts_with(&p.pk_fingerprint)
            })
        {
            self.attempt.endpoints.push_front(peer.endpoint);
        }
        self.next_direct(now);
        self.finish()
    }

    /// Report WebSocket open before sending the hello. False means close the late socket.
    pub(crate) fn opened(&mut self, generation: u32) -> bool {
        let Some(link) = self.links.iter_mut().find(|l| l.generation == generation) else {
            return false;
        };
        if !matches!(link.phase, Phase::Dialing) || link.handshake_expired(now()) {
            return false;
        }
        link.phase = Phase::Open;
        true
    }

    /// Report every successfully decoded frame, including pong.
    pub(crate) fn received(&mut self, generation: u32) {
        if let Some(link) = self.links.iter_mut().find(|l| l.generation == generation)
            && !matches!(link.phase, Phase::Dialing)
        {
            link.received(now());
        }
    }

    /// A paired workspace must never silently return to interactive pairing.
    pub(crate) fn pending(&mut self, generation: u32) -> Vec<ConnectionEvent> {
        if !self
            .links
            .iter()
            .any(|l| l.generation == generation && matches!(l.phase, Phase::Open))
        {
            return vec![];
        }
        self.failed(
            generation,
            "ERR_REPAIR_REQUIRED".into(),
            "请在远程访问中移除此 PC，然后重新扫码配对".into(),
        )
    }

    /// Pass the verified binding's routes. Keep its credentials on the transport until online.
    pub(crate) fn authorized(
        &mut self,
        generation: u32,
        routes: ConnectionRoutes,
    ) -> Vec<ConnectionEvent> {
        let Some(index) = self
            .links
            .iter()
            .position(|l| l.generation == generation && matches!(l.phase, Phase::Open))
        else {
            return vec![];
        };
        let now = now();
        if self.links[index].handshake_expired(now) {
            self.lost(generation, "", "", now);
            return self.finish();
        }
        if !self.same_identity(&routes) {
            return self.failed(
                generation,
                "ERR_HOST_KEY_MISMATCH".into(),
                "PC 身份公钥已更改".into(),
            );
        }
        self.links[index].received(now);
        self.links[index].phase = Phase::Waiting(routes);
        if self.busy && self.active().is_some() {
            self.events
                .push(ConnectionEvent::presence(generation, false));
        } else {
            self.promote(now);
        }
        self.finish()
    }

    /// Include outstanding requests, pending options and whole attachment transfers.
    pub(crate) fn set_busy(&mut self, generation: u32, busy: bool) -> Vec<ConnectionEvent> {
        if self.active() != Some(generation) {
            return vec![];
        }
        self.busy = busy;
        if !busy {
            self.promote(now());
        }
        self.finish()
    }

    /// Report handshake, read, write or close failures with errorCode and formatAccessError.
    pub(crate) fn failed(
        &mut self,
        generation: u32,
        code: String,
        message: String,
    ) -> Vec<ConnectionEvent> {
        self.lost(generation, &code, &message, now());
        self.finish()
    }

    /// Recheck current deadlines so an obsolete wakeup cannot affect a replacement link.
    pub(crate) fn tick(&mut self) -> Vec<ConnectionEvent> {
        let now = now();
        if self.background_until.is_some_and(|at| at <= now) {
            self.offline("background_timeout");
            return self.finish();
        }
        let mut expired = Vec::new();
        for link in &mut self.links {
            let deadline = link.deadline();
            if now < deadline {
                continue;
            }
            if matches!(link.phase, Phase::Active | Phase::Waiting(_))
                && now + PROBE_MS >= link.silent_until
                && (now < link.silent_until || now >= link.silent_until + SUSPEND_DRIFT_MS)
            {
                link.probe(now, &mut self.events);
            }
            if link.silent_until <= now || link.handshake_expired(now) {
                expired.push(link.generation);
            } else if link.ping_at <= now {
                self.events.push(link.ping(now));
            }
        }
        for generation in expired {
            self.lost(generation, "", "", now);
        }
        if self.attempt.discovery.is_some_and(|(_, at)| at <= now) {
            self.attempt.discovery = None;
            self.next_direct(now);
        }
        if let Some((retry, at)) = self.retry
            && at <= now
        {
            self.retry = None;
            match retry {
                Retry::Connect => self.connect(now, true),
                Retry::Relay => self.dial_relay(now),
            }
        }
        self.finish()
    }

    pub(crate) fn close(&mut self) -> Vec<ConnectionEvent> {
        self.closed = true;
        self.cancel_attempt();
        self.close_active();
        self.finish()
    }

    pub(crate) fn deadline(&self) -> Option<u64> {
        if self.closed {
            return None;
        }
        self.links
            .iter()
            .map(Link::deadline)
            .chain(self.attempt.discovery.map(|(_, at)| at))
            .chain(self.retry.map(|(_, at)| at))
            .chain(self.background_until)
            .min()
    }
}

impl NativeConnection {
    fn same_identity(&self, routes: &ConnectionRoutes) -> bool {
        self.routes.pc == routes.pc && self.routes.host_pk == routes.host_pk
    }

    fn active(&self) -> Option<u32> {
        self.links
            .iter()
            .find(|l| matches!(l.phase, Phase::Active))
            .map(|l| l.generation)
    }

    fn can_connect(&self) -> bool {
        !self.closed
            && !self.rejected
            && (self.background_since.is_none() || self.keep_alive)
            && matches!(self.network, Some((true, _)))
    }

    fn allow_direct(&self) -> bool {
        self.routes.relay_url.is_none() || !matches!(self.network, Some((_, NetworkKind::Cellular)))
    }

    fn finish(&mut self) -> Vec<ConnectionEvent> {
        std::mem::take(&mut self.events)
    }

    fn cancel_attempt(&mut self) {
        self.retry = None;
        self.attempt = Attempt::default();
        self.links.retain(|link| {
            if matches!(link.phase, Phase::Active) {
                return true;
            }
            self.events
                .push(ConnectionEvent::new(Kind::Close, link.generation));
            false
        });
    }

    fn close_active(&mut self) {
        self.busy = false;
        self.stable_at = None;
        self.background_until = None;
        if let Some(index) = self
            .links
            .iter()
            .position(|l| matches!(l.phase, Phase::Active))
        {
            self.events.push(ConnectionEvent::new(
                Kind::Close,
                self.links.remove(index).generation,
            ));
        }
    }

    fn offline(&mut self, reason: &'static str) {
        self.close_active();
        self.events.push(ConnectionEvent {
            code: Some(reason.into()),
            ..ConnectionEvent::new(Kind::Offline, 0)
        });
    }

    fn connect(&mut self, now: u64, reconnecting: bool) {
        if !self.can_connect()
            || self.attempt.discovery.is_some()
            || self
                .links
                .iter()
                .any(|l| !matches!(l.phase, Phase::Active) || l.mode == ConnectionMode::Direct)
        {
            return;
        }
        self.cancel_attempt();
        if self.active().is_none() {
            let kind = if reconnecting {
                Kind::Reconnecting
            } else {
                Kind::Connecting
            };
            self.events.push(ConnectionEvent::new(kind, 0));
            self.dial_relay(now);
        } else if self.background_since.is_some() {
            return;
        }
        if !self.allow_direct() {
            return;
        }
        self.attempt
            .endpoints
            .extend(self.routes.direct_endpoints.iter().cloned());
        self.generation += 1;
        self.attempt.discovery = Some((self.generation, now + DIRECT_TIMEOUT_MS));
        self.events
            .push(ConnectionEvent::new(Kind::Discover, self.generation));
        self.next_direct(now);
    }

    fn dial_relay(&mut self, now: u64) {
        if let Some(url) = self.routes.relay_url.clone() {
            self.dial(ConnectionMode::Relay, url, now);
        }
    }

    fn dial(&mut self, mode: ConnectionMode, url: String, now: u64) {
        self.generation += 1;
        let timeout = if mode == ConnectionMode::Direct {
            DIRECT_TIMEOUT_MS
        } else {
            RELAY_HANDSHAKE_MS
        };
        let link = Link {
            generation: self.generation,
            mode,
            url,
            phase: Phase::Dialing,
            handshake_until: now + timeout,
            ping_at: now + HEARTBEAT_MS,
            silent_until: now + DISCONNECT_MS,
            probing: false,
        };
        self.events.push(link.route_event(Kind::Dial));
        self.links.push(link);
    }

    fn next_direct(&mut self, now: u64) {
        if !self.can_connect() || self.links.iter().any(|l| l.mode == ConnectionMode::Direct) {
            return;
        }
        while self.allow_direct()
            && let Some(url) = self.attempt.endpoints.pop_front()
        {
            if !url.is_empty() && !self.attempt.tried.contains(&url) {
                self.attempt.tried.push(url.clone());
                self.dial(ConnectionMode::Direct, url, now);
                return;
            }
        }
        if self.attempt.discovery.is_some() || self.retry.is_some() {
            return;
        }
        if self.active().is_some() {
            if self.allow_direct() && self.background_since.is_none() {
                self.retry = Some((Retry::Connect, now + DIRECT_RETRY_MS));
            }
        } else if self.links.is_empty() {
            let error = self.attempt.access_error.take();
            self.offline(if error.is_some() {
                "access_denied"
            } else {
                "connect_failed"
            });
            if let Some(error) = error {
                self.events.push(error);
            } else {
                self.backoff(Retry::Connect, now);
            }
        }
    }

    fn promote(&mut self, now: u64) -> bool {
        let Some(index) = self
            .links
            .iter()
            .position(|l| matches!(l.phase, Phase::Waiting(_)) && l.silent_until > now)
        else {
            return false;
        };
        let mut link = self.links.remove(index);
        let Phase::Waiting(routes) = link.phase else {
            unreachable!()
        };
        link.phase = Phase::Active;
        self.routes = routes;
        self.close_active();
        self.stable_at = Some(now + STABLE_MS);
        self.retry = None;
        self.attempt.access_error = None;
        let direct = link.mode == ConnectionMode::Direct;
        self.events.push(ConnectionEvent::presence(
            link.generation,
            self.background_since.is_none(),
        ));
        self.events.push(link.route_event(Kind::Online));
        self.links.push(link);
        if direct || self.background_since.is_some() || !self.allow_direct() {
            self.cancel_attempt();
        } else {
            self.attempt
                .endpoints
                .extend(self.routes.direct_endpoints.iter().cloned());
            self.next_direct(now);
        }
        true
    }

    fn backoff(&mut self, retry: Retry, now: u64) {
        self.retry = Some((retry, now + BACKOFF_MS[self.failures]));
        self.failures = (self.failures + 1).min(BACKOFF_MS.len() - 1);
    }

    fn lost(&mut self, generation: u32, code: &str, message: &str, now: u64) {
        let Some(index) = self.links.iter().position(|l| l.generation == generation) else {
            return;
        };
        let link = self.links.remove(index);
        self.events
            .push(ConnectionEvent::new(Kind::Close, generation));
        let was_active = matches!(link.phase, Phase::Active);
        let rejected = matches!(code, "ERR_NOT_AUTHORIZED" | "ERR_REPAIR_REQUIRED");
        let access = matches!(code, "ERR_ACCESS_DENIED" | "ERR_HOST_KEY_MISMATCH")
            || (code.is_empty() && message.contains("公钥"));
        let error = || ConnectionEvent {
            code: Some(code.into()),
            message: Some(message.into()),
            ..ConnectionEvent::new(Kind::Error, generation)
        };
        if was_active && self.stable_at.is_some_and(|at| at <= now) {
            self.failures = 0;
        }
        if rejected || (was_active && access) {
            self.cancel_attempt();
            self.rejected |= rejected;
            if self.active().is_none() {
                self.offline(if rejected {
                    "authorization_rejected"
                } else {
                    "access_denied"
                });
                self.events.push(error());
            }
            return;
        }
        if was_active && self.promote(now) {
            return;
        }
        if !was_active {
            if access && self.attempt.access_error.is_none() {
                self.attempt.access_error = Some(error());
            }
            self.next_direct(now);
            return;
        }

        self.offline(match code {
            "ETIMEDOUT" => "write_timeout",
            "ERR_WS_WRITE" => "write_failed",
            "ERR_WS_READ" => "read_failed",
            "ERR_SESSION_CLOSED" => "peer_closed",
            _ if link.silent_until <= now => "heartbeat_timeout",
            _ => "protocol_error",
        });
        if !self.can_connect() {
            return;
        }
        if link.mode == ConnectionMode::Direct && self.routes.relay_url.is_some() {
            self.connect(now, true);
        } else if link.mode == ConnectionMode::Relay
            && self.routes.relay_url.is_some()
            && (self.attempt.discovery.is_some() || !self.links.is_empty())
        {
            // Preserve the ongoing LAN handshake and discovery across relay loss.
            self.backoff(Retry::Relay, now);
        } else {
            self.cancel_attempt();
            self.backoff(Retry::Connect, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::time::Clock;
    use std::time::{Duration, UNIX_EPOCH};

    fn routes() -> ConnectionRoutes {
        ConnectionRoutes {
            pc: "studio".into(),
            host_pk: "abcd".repeat(16),
            relay_url: Some("wss://relay/ws".into()),
            direct_endpoints: vec!["ws://saved/ws".into()],
        }
    }

    fn context(active: bool) -> ConnectionContext {
        ConnectionContext {
            active,
            online: true,
            network_kind: "wifi".into(),
            keep_alive: false,
            terminal_keep_alive: false,
            routes: None,
        }
    }

    fn advance(ms: u64) {
        let clock = nsh_core::time::current();
        clock.advance_to(clock.now() + Duration::from_millis(ms));
    }

    fn event(events: &[ConnectionEvent], kind: Kind) -> &ConnectionEvent {
        events.iter().find(|e| e.kind == kind).unwrap()
    }

    fn dial(events: &[ConnectionEvent], mode: ConnectionMode) -> u32 {
        events
            .iter()
            .find(|e| e.kind == Kind::Dial && e.mode == Some(mode))
            .unwrap()
            .generation
    }

    fn start() -> (NativeConnection, u32, u32, u32) {
        let mut c = NativeConnection::new(routes());
        let events = c.update(context(true));
        (
            c,
            dial(&events, ConnectionMode::Direct),
            dial(&events, ConnectionMode::Relay),
            event(&events, Kind::Discover).generation,
        )
    }

    fn waiting_direct() -> (NativeConnection, u32, u32) {
        let (mut c, direct, relay, _) = start();
        assert!(c.opened(relay));
        assert_eq!(
            event(&c.authorized(relay, routes()), Kind::Online).generation,
            relay
        );
        c.set_busy(relay, true);
        assert!(c.opened(direct));
        let waiting = c.authorized(direct, routes());
        assert_eq!(event(&waiting, Kind::Presence).active, Some(false));
        assert_eq!(c.active(), Some(relay));
        (c, direct, relay)
    }

    #[test]
    fn relay_serves_until_authenticated_direct_can_take_over() {
        let _guard = Clock::manual(UNIX_EPOCH).enter();
        let (mut c, direct, relay) = waiting_direct();
        advance(DISCONNECT_MS - 1);
        c.received(direct);
        advance(1);
        assert!(c.set_busy(direct, false).is_empty());
        let events = c.set_busy(relay, false);
        assert_eq!(event(&events, Kind::Close).generation, relay);
        assert_eq!(event(&events, Kind::Online).generation, direct);
        assert!(
            c.failed(relay, "ERR_NOT_AUTHORIZED".into(), String::new())
                .is_empty()
        );
        let recovery = c.failed(direct, String::new(), String::new());
        assert_ne!(dial(&recovery, ConnectionMode::Relay), relay);
        assert_ne!(dial(&recovery, ConnectionMode::Direct), direct);
    }

    #[test]
    fn rejection_blocks_network_and_resume_retries_until_binding_replaced() {
        let (mut c, direct, relay, _) = start();
        assert!(c.opened(direct));
        let events = c.pending(direct);
        assert_eq!(
            event(&events, Kind::Error).code.as_deref(),
            Some("ERR_REPAIR_REQUIRED")
        );
        assert!(!c.opened(relay));
        c.update(context(false));
        assert!(c.update(context(true)).is_empty());
        assert!(
            c.update(ConnectionContext {
                network_kind: "cell".into(),
                ..context(true)
            })
            .is_empty()
        );
        assert!(c.deadline().is_none());
        let retry = c.update(ConnectionContext {
            routes: Some(routes()),
            network_kind: "cell".into(),
            ..context(true)
        });
        let new_relay = dial(&retry, ConnectionMode::Relay);
        c.failed(new_relay, "ERR_NOT_AUTHORIZED".into(), "denied".into());
        assert!(c.deadline().is_none());
    }
}
