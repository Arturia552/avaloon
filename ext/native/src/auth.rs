use crate::{
    app_server,
    process::{self, Cancellation, Cli, Pipes, ProcessTree},
    state::{State, field, id, now},
};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::ErrorKind,
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, OnceLock, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::ChildStdin,
    sync::{Notify, oneshot},
    time::{Instant, timeout},
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const CLI_TIMEOUT: Duration = Duration::from_secs(15);
const AGY_URL_WAIT: Duration = Duration::from_secs(15);
const AGY_BROWSER_SNIFF: Duration = Duration::from_millis(300);
const URL_DEBOUNCE: Duration = Duration::from_millis(250);
const CANCEL_WAIT: Duration = Duration::from_secs(3);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
const LOGIN_LIFETIME: Duration = Duration::from_secs(15 * 60);
const CAPTURE_LIMIT: usize = 32 * 1024;

pub(crate) const CANCEL_ROUTE: &str = "/auth/login/cancel";

pub(crate) fn is_route(path: &str) -> bool {
    matches!(
        path,
        "/auth/status"
            | "/auth/login/start"
            | "/auth/login/submit"
            | "/auth/login/submit-code"
            | CANCEL_ROUTE
            | "/auth/logout"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AuthProvider {
    Codex,
    Antigravity,
}

impl AuthProvider {
    fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    const fn supported_methods(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &["browser", "device_code"],
            Self::Antigravity => &["browser", "code"],
        }
    }
}

impl TryFrom<&str> for AuthProvider {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self> {
        match value {
            "codex" => Ok(Self::Codex),
            "antigravity" => Ok(Self::Antigravity),
            other => bail!("不支持的认证引擎 {other}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuthMode {
    Chatgpt,
    ApiKey,
    GoogleOauth,
    External,
    None,
}

impl AuthMode {
    const fn as_shared_mode(self) -> Option<&'static str> {
        match self {
            Self::Chatgpt => Some("chatgpt"),
            Self::ApiKey => Some("api_key"),
            Self::GoogleOauth => Some("google"),
            Self::External => Some("external"),
            Self::None => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AccountSummary {
    pub auth_mode: AuthMode,
    pub email: Option<String>,
    pub plan_type: Option<String>,
    pub workspace_name: Option<String>,
    pub label: Option<String>,
}

impl AccountSummary {
    fn labeled(auth_mode: AuthMode, label: impl Into<String>) -> Self {
        Self {
            auth_mode,
            email: None,
            plan_type: None,
            workspace_name: None,
            label: Some(label.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LoginMode {
    Browser,
    DeviceCode,
    NoBrowser,
}

impl LoginMode {
    const fn as_method(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::DeviceCode => "device_code",
            Self::NoBrowser => "code",
        }
    }
}

impl TryFrom<&str> for LoginMode {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self> {
        match value {
            "browser" => Ok(Self::Browser),
            "device_code" => Ok(Self::DeviceCode),
            "no_browser" | "code" => Ok(Self::NoBrowser),
            other => bail!("不支持的登录模式 {other}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LoginStatus {
    Starting,
    Pending,
    Submitting,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingLogin {
    pub login_id: String,
    pub provider: AuthProvider,
    pub mode: LoginMode,
    pub status: LoginStatus,
    pub auth_url: Option<String>,
    pub verification_url: Option<String>,
    pub user_code: Option<String>,
    pub awaiting_code: bool,
    pub started_at: i64,
    pub error: Option<String>,
}

impl PendingLogin {
    fn is_active(&self) -> bool {
        matches!(
            self.status,
            LoginStatus::Starting | LoginStatus::Pending | LoginStatus::Submitting
        )
    }

    const fn shared_state(&self) -> &'static str {
        match self.status {
            LoginStatus::Starting => "starting",
            LoginStatus::Pending if self.awaiting_code => "awaiting_code",
            LoginStatus::Pending => "pending",
            LoginStatus::Submitting => "completing",
            LoginStatus::Succeeded => "completed",
            LoginStatus::Failed => "failed",
        }
    }
}

impl Serialize for PendingLogin {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire<'a> {
            login_id: &'a str,
            provider: AuthProvider,
            mode: LoginMode,
            method: &'static str,
            status: LoginStatus,
            state: &'static str,
            auth_url: &'a Option<String>,
            verification_url: &'a Option<String>,
            user_code: &'a Option<String>,
            awaiting_code: bool,
            requires_code: bool,
            started_at: i64,
            error: &'a Option<String>,
        }
        Wire {
            login_id: &self.login_id,
            provider: self.provider,
            mode: self.mode,
            method: self.mode.as_method(),
            status: self.status,
            state: self.shared_state(),
            auth_url: &self.auth_url,
            verification_url: &self.verification_url,
            user_code: &self.user_code,
            awaiting_code: self.awaiting_code,
            requires_code: self.mode == LoginMode::NoBrowser,
            started_at: self.started_at,
            error: &self.error,
        }
        .serialize(serializer)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderAuthState {
    pub provider: AuthProvider,
    pub installed: bool,
    pub version: String,
    pub ready: bool,
    pub account: Option<AccountSummary>,
    pub login: Option<PendingLogin>,
}

impl Serialize for ProviderAuthState {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire<'a> {
            provider: AuthProvider,
            installed: bool,
            version: &'a str,
            ready: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            auth_mode: Option<&'static str>,
            supported_methods: &'static [&'static str],
            account: &'a Option<AccountSummary>,
            login: &'a Option<PendingLogin>,
        }
        let auth_mode = self
            .account
            .as_ref()
            .and_then(|acct| acct.auth_mode.as_shared_mode());
        let supported_methods: &'static [&'static str] = if self.installed {
            self.provider.supported_methods()
        } else {
            &[]
        };
        Wire {
            provider: self.provider,
            installed: self.installed,
            version: &self.version,
            ready: self.ready,
            auth_mode,
            supported_methods,
            account: &self.account,
            login: &self.login,
        }
        .serialize(serializer)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProvidersAuthMap {
    pub codex: ProviderAuthState,
    pub antigravity: ProviderAuthState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AuthStatusSnapshot {
    pub updated_at: i64,
    pub active_tasks: usize,
    pub can_manage: bool,
    pub providers: ProvidersAuthMap,
}

struct DoneSignal {
    done: Mutex<bool>,
    cv: Condvar,
    notify: Notify,
}

impl DoneSignal {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Mutex::new(false),
            cv: Condvar::new(),
            notify: Notify::new(),
        })
    }

    fn mark_done(&self) {
        *self.done.lock().expect("auth done lock poisoned") = true;
        self.cv.notify_all();
        self.notify.notify_waiters();
    }

    async fn wait_async(&self, limit: Duration) -> bool {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if *self.done.lock().expect("auth done lock poisoned") {
            return true;
        }
        timeout(limit, notified).await.is_ok()
    }

    fn wait_sync(&self, limit: Duration) -> bool {
        let done = self.done.lock().expect("auth done lock poisoned");
        let (done, _) = self
            .cv
            .wait_timeout_while(done, limit, |finished| !*finished)
            .expect("auth done lock poisoned");
        *done
    }
}

struct MarkDone(Arc<DoneSignal>);

impl Drop for MarkDone {
    fn drop(&mut self) {
        self.0.mark_done();
    }
}

enum LoginHandle {
    Codex {
        client: app_server::Client,
        cancel: Cancellation,
        done: Arc<DoneSignal>,
    },
    Antigravity {
        stdin: Option<ChildStdin>,
        cancel: Cancellation,
        done: Arc<DoneSignal>,
    },
    Terminal,
}

struct ProviderSession {
    pending: PendingLogin,
    handle: LoginHandle,
}

#[derive(Default)]
struct AuthInner {
    codex: Option<ProviderSession>,
    antigravity: Option<ProviderSession>,
}

impl AuthInner {
    fn slot(&self, provider: AuthProvider) -> &Option<ProviderSession> {
        match provider {
            AuthProvider::Codex => &self.codex,
            AuthProvider::Antigravity => &self.antigravity,
        }
    }

    fn slot_mut(&mut self, provider: AuthProvider) -> &mut Option<ProviderSession> {
        match provider {
            AuthProvider::Codex => &mut self.codex,
            AuthProvider::Antigravity => &mut self.antigravity,
        }
    }
}

#[derive(Default)]
pub(crate) struct Auth {
    codex_op: tokio::sync::Mutex<()>,
    agy_op: tokio::sync::Mutex<()>,
    inner: Mutex<AuthInner>,
}

impl Auth {
    fn op_lock(&self, provider: AuthProvider) -> &tokio::sync::Mutex<()> {
        match provider {
            AuthProvider::Codex => &self.codex_op,
            AuthProvider::Antigravity => &self.agy_op,
        }
    }

    fn pending_snapshot(&self, provider: AuthProvider) -> Option<PendingLogin> {
        self.inner
            .lock()
            .expect("auth state lock poisoned")
            .slot(provider)
            .as_ref()
            .map(|session| session.pending.clone())
    }

    fn signal_cancel(&self, provider: AuthProvider, expected_login_id: Option<&str>) {
        let mut inner = self.inner.lock().expect("auth state lock poisoned");
        let Some(session) = inner.slot_mut(provider).as_mut() else {
            return;
        };
        if expected_login_id.is_some_and(|wanted| session.pending.login_id != wanted) {
            return;
        }
        match &mut session.handle {
            LoginHandle::Codex { cancel, .. } => cancel.cancel(),
            LoginHandle::Antigravity { stdin, cancel, .. } => {
                cancel.cancel();
                stdin.take();
            }
            LoginHandle::Terminal => {}
        }
    }

    fn take_session(
        &self,
        provider: AuthProvider,
        expected_login_id: Option<&str>,
    ) -> Option<ProviderSession> {
        let mut inner = self.inner.lock().expect("auth state lock poisoned");
        let slot = inner.slot_mut(provider);
        let matches = slot.as_ref().is_some_and(|session| {
            expected_login_id.is_none_or(|wanted| session.pending.login_id == wanted)
        });
        if matches { slot.take() } else { None }
    }

    /// Cancels and cleans up all in-flight login watchers and child processes.
    pub(crate) fn shutdown(&self) {
        let sessions = {
            let mut inner = self.inner.lock().expect("auth state lock poisoned");
            [inner.codex.take(), inner.antigravity.take()]
        };
        let mut dones = Vec::new();
        for session in sessions.into_iter().flatten() {
            match session.handle {
                LoginHandle::Codex { cancel, done, .. } => {
                    cancel.cancel();
                    dones.push(done);
                }
                LoginHandle::Antigravity {
                    mut stdin,
                    cancel,
                    done,
                } => {
                    cancel.cancel();
                    drop(stdin.take());
                    dones.push(done);
                }
                LoginHandle::Terminal => {}
            }
        }
        for done in dones {
            done.wait_sync(SHUTDOWN_WAIT);
        }
    }
}

impl Drop for Auth {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn finish_cancelled_session(session: ProviderSession) {
    match session.handle {
        LoginHandle::Codex {
            client,
            cancel,
            done,
        } => {
            cancel.cancel();
            if session.pending.is_active() {
                let _ = client
                    .request(
                        "account/login/cancel",
                        json!({ "loginId": session.pending.login_id }),
                        CLI_TIMEOUT,
                    )
                    .await;
            }
            done.wait_async(CANCEL_WAIT).await;
        }
        LoginHandle::Antigravity {
            mut stdin,
            cancel,
            done,
        } => {
            cancel.cancel();
            drop(stdin.take());
            done.wait_async(CANCEL_WAIT).await;
        }
        LoginHandle::Terminal => {}
    }
}

pub(crate) fn on_auth_changed(st: &State, provider: AuthProvider) {
    match provider {
        AuthProvider::Codex => {
            st.app_servers.quota.invalidate();
            st.agent.clear_codex_models_cache();
            if st.active() == 0 {
                st.app_servers.close_policy_clients();
            }
        }
        AuthProvider::Antigravity => {
            st.antigravity_quota.invalidate();
            st.agent.clear_agy_options_cache();
            if st.active() == 0 {
                st.acp_servers.close_all();
            }
        }
    }
    st.notify("auth");
    st.notify("quota");
}

pub(crate) fn parse_codex_account(result: &Value) -> (bool, Option<AccountSummary>) {
    let Some(account) = result.get("account") else {
        return (false, None);
    };
    if account.is_null() {
        return if result["requiresOpenaiAuth"] == false {
            (
                true,
                Some(AccountSummary::labeled(AuthMode::External, "外部提供商")),
            )
        } else {
            (false, None)
        };
    }
    match account["type"].as_str() {
        Some("chatgpt") => {
            let email = non_empty_string(&account["email"]);
            let plan_type = non_empty_string(&account["planType"]);
            let workspace_name = non_empty_string(&account["workspaceName"]);
            let label = email
                .clone()
                .or_else(|| workspace_name.clone())
                .or_else(|| Some("ChatGPT".to_owned()));
            (
                true,
                Some(AccountSummary {
                    auth_mode: AuthMode::Chatgpt,
                    email,
                    plan_type,
                    workspace_name,
                    label,
                }),
            )
        }
        Some("apiKey") => (
            true,
            Some(AccountSummary::labeled(AuthMode::ApiKey, "API Key")),
        ),
        Some("amazonBedrock") => (
            true,
            Some(AccountSummary::labeled(
                AuthMode::External,
                "Amazon Bedrock",
            )),
        ),
        Some("gcp") => (
            true,
            Some(AccountSummary::labeled(AuthMode::External, "Google Cloud")),
        ),
        Some(other) if !other.trim().is_empty() => (
            true,
            Some(AccountSummary::labeled(AuthMode::External, other.trim())),
        ),
        _ => (false, None),
    }
}

fn non_empty_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(next) = chars.next() {
                    if next == '\x07' {
                        break;
                    }
                    if next == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => break,
        }
    }
    out
}

fn parse_auth_mode_hint(hint: &str) -> Option<AuthMode> {
    let lower = hint.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let normalized = lower.replace(['_', '-'], " ");
    if normalized.contains("google cloud")
        || normalized.contains("application default")
        || normalized.contains("adc")
        || normalized.contains("workforce")
        || normalized.contains("wif")
        || normalized.contains("vertex")
    {
        Some(AuthMode::External)
    } else if lower.contains("google") || lower.contains("oauth") {
        Some(AuthMode::GoogleOauth)
    } else if lower.contains("api") && lower.contains("key") {
        Some(AuthMode::ApiKey)
    } else if lower.contains("chatgpt") {
        Some(AuthMode::Chatgpt)
    } else if lower == "none" {
        Some(AuthMode::None)
    } else {
        Some(AuthMode::External)
    }
}

fn signed_in_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:signed|logged)\s+in\s+as\s+(.+?)(?:\s*\(([^)]+)\))?\.?\s*$")
            .expect("valid signed-in regex")
    })
}

fn signed_in_mode_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:signed|logged)\s+in\s+(?:\(([^)]+)\)|(?:via|with)\s+(.+?))\.?\s*$",
        )
        .expect("valid signed-in mode regex")
    })
}

fn email_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}").expect("valid email regex")
    })
}

fn looks_like_email(value: &str) -> bool {
    !value.contains(char::is_whitespace) && email_regex().is_match(value)
}

/// Parses account details from `agy login --status` output when exit code was 0.
/// Returns `None` on empty or unrecognizable output so callers can gracefully fall back
/// to `ready = true, account = null`.
pub(crate) fn parse_agy_account_status(raw: &str) -> Option<AccountSummary> {
    let cleaned = strip_ansi(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("not signed in") || lower.contains("not logged in") {
        return None;
    }

    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && val.is_object()
    {
        let email = non_empty_string(&val["email"]);
        let plan_type =
            non_empty_string(&val["planType"]).or_else(|| non_empty_string(&val["plan_type"]));
        let workspace_name = non_empty_string(&val["workspaceName"])
            .or_else(|| non_empty_string(&val["workspace_name"]));
        let label = non_empty_string(&val["label"])
            .or_else(|| non_empty_string(&val["name"]))
            .or_else(|| email.clone())
            .or_else(|| workspace_name.clone());
        let mode_raw = non_empty_string(&val["authMode"])
            .or_else(|| non_empty_string(&val["auth_mode"]))
            .or_else(|| non_empty_string(&val["method"]))
            .or_else(|| non_empty_string(&val["type"]));
        let auth_mode = mode_raw
            .as_deref()
            .and_then(parse_auth_mode_hint)
            .unwrap_or_else(|| {
                if email.is_some() {
                    AuthMode::GoogleOauth
                } else {
                    AuthMode::External
                }
            });
        if email.is_some() || label.is_some() || mode_raw.is_some() {
            return Some(AccountSummary {
                auth_mode,
                email,
                plan_type,
                workspace_name,
                label,
            });
        }
    }

    for line in trimmed.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(caps) = signed_in_regex().captures(line) {
            let who = caps
                .get(1)
                .map(|m| m.as_str().trim().trim_end_matches('.'))
                .unwrap_or_default();
            if who.is_empty() {
                continue;
            }
            let mode_hint = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            let email = looks_like_email(who).then(|| who.to_owned());
            let auth_mode = parse_auth_mode_hint(mode_hint).unwrap_or_else(|| {
                if email.is_some() {
                    AuthMode::GoogleOauth
                } else {
                    AuthMode::External
                }
            });
            return Some(AccountSummary {
                auth_mode,
                email,
                plan_type: None,
                workspace_name: None,
                label: Some(who.to_owned()),
            });
        }
    }

    if let Some(found) = email_regex().find(trimmed) {
        let email = found.as_str().to_owned();
        let auth_mode = if lower.contains("api key") {
            AuthMode::ApiKey
        } else {
            AuthMode::GoogleOauth
        };
        return Some(AccountSummary {
            auth_mode,
            email: Some(email.clone()),
            plan_type: None,
            workspace_name: None,
            label: Some(email),
        });
    }

    if lower.contains("api key") && (lower.contains("signed in") || lower.contains("logged in")) {
        return Some(AccountSummary::labeled(AuthMode::ApiKey, "API Key"));
    }

    for line in trimmed.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(caps) = signed_in_mode_regex().captures(line) {
            let Some(raw_mode) = caps.get(1).or_else(|| caps.get(2)) else {
                continue;
            };
            let mode = raw_mode.as_str().trim().trim_end_matches('.').trim();
            if mode.is_empty() {
                continue;
            }
            if let Some(auth_mode) = parse_auth_mode_hint(mode) {
                return Some(AccountSummary::labeled(auth_mode, mode));
            }
        }
    }

    None
}

enum UrlScan {
    None,
    Complete(String),
    MaybePartial(String),
}

fn trim_url_candidate(raw: &str) -> &str {
    let mut candidate = raw.trim_end_matches(['.', ',', ';', '\'', '"', '<', '>', ']']);
    while candidate.ends_with(')') {
        let opens = candidate.chars().filter(|&c| c == '(').count();
        let closes = candidate.chars().filter(|&c| c == ')').count();
        if closes > opens {
            candidate = &candidate[..candidate.len() - 1];
        } else {
            break;
        }
    }
    candidate
}

fn scan_url(raw: &str) -> UrlScan {
    let cleaned = strip_ansi(raw);
    let mut best_partial = None;
    let mut search_from = 0;
    while search_from < cleaned.len() {
        let slice = &cleaned[search_from..];
        let next_pos = [slice.find("https://"), slice.find("http://")]
            .into_iter()
            .flatten()
            .min();
        let Some(rel_start) = next_pos else {
            break;
        };
        let start = search_from + rel_start;
        let rest = &cleaned[start..];
        let end_rel = rest
            .find(|c: char| {
                c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>')
            })
            .unwrap_or(rest.len());
        let reached_eof = start + end_rel == cleaned.len();
        let candidate = trim_url_candidate(&rest[..end_rel]);
        if let Ok(parsed) = url::Url::parse(candidate)
            && matches!(parsed.scheme(), "http" | "https")
            && parsed.host_str().is_some()
        {
            if !reached_eof {
                return UrlScan::Complete(candidate.to_owned());
            }
            best_partial = Some(candidate.to_owned());
        }
        search_from = start + end_rel.max(1);
    }
    match best_partial {
        Some(url) => UrlScan::MaybePartial(url),
        None => UrlScan::None,
    }
}

fn first_non_empty_line(text: &str) -> String {
    strip_ansi(text)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn combine_output(stdout: &[u8], stderr: &str) -> String {
    let out = String::from_utf8_lossy(stdout);
    let out_trimmed = out.trim();
    let err_trimmed = stderr.trim();
    if !out_trimmed.is_empty() {
        out_trimmed.to_owned()
    } else {
        err_trimmed.to_owned()
    }
}

fn failure_summary(stdout: &[u8], stderr: &[u8], code: Option<i32>) -> String {
    let err = strip_ansi(&String::from_utf8_lossy(stderr));
    let out = strip_ansi(&String::from_utf8_lossy(stdout));
    let err = err.trim();
    let out = out.trim();
    match (err.is_empty(), out.is_empty()) {
        (false, _) => err.to_owned(),
        (true, false) => out.to_owned(),
        (true, true) => format!("退出码 {}", code.unwrap_or(-1)),
    }
}

fn push_bounded(buf: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    buf.extend_from_slice(bytes);
    if buf.len() > CAPTURE_LIMIT {
        let excess = buf.len() - CAPTURE_LIMIT;
        buf.drain(..excess);
    }
}

async fn run_cli_probe_with_cancel(
    mut cmd: Command,
    args: &[&str],
    limit: Duration,
    cancel: &Cancellation,
) -> Result<process::CapturedOutput> {
    cmd.args(args);
    match timeout(limit, process::run_separated_async(cmd, cancel)).await {
        Ok(result) => result,
        Err(_) => {
            cancel.cancel();
            bail!("CLI 探测超时")
        }
    }
}

async fn run_cli_probe(
    cmd: Command,
    args: &[&str],
    limit: Duration,
) -> Result<process::CapturedOutput> {
    let cancel = Cancellation::default();
    run_cli_probe_with_cancel(cmd, args, limit, &cancel).await
}

async fn probe_cli_version(st: &Arc<State>, provider: AuthProvider) -> String {
    let cli = match provider {
        AuthProvider::Codex => Cli::Codex,
        AuthProvider::Antigravity => Cli::Antigravity,
    };
    match run_cli_probe(st.agent.command(cli), &["--version"], PROBE_TIMEOUT).await {
        Ok(out) if out.code == 0 => first_non_empty_line(&combine_output(&out.stdout, &out.stderr)),
        _ => String::new(),
    }
}

async fn read_codex_account(
    st: &Arc<State>,
    config: app_server::Config,
) -> (bool, Option<AccountSummary>) {
    let Ok(client) = st.app_servers.connect(config).await else {
        return (false, None);
    };
    let Ok(account_res) = client
        .request(
            "account/read",
            json!({ "refreshToken": false }),
            PROBE_TIMEOUT,
        )
        .await
    else {
        return (false, None);
    };
    parse_codex_account(&account_res)
}

async fn probe_provider_ready(st: &Arc<State>, provider: AuthProvider) -> bool {
    match provider {
        AuthProvider::Codex => read_codex_account(st, st.agent.codex_config()).await.0,
        AuthProvider::Antigravity => run_cli_probe(
            st.agent.command(Cli::Antigravity),
            &["login", "--status"],
            PROBE_TIMEOUT,
        )
        .await
        .is_ok_and(|out| out.code == 0),
    }
}

async fn probe_codex_core(st: &Arc<State>) -> (bool, String, bool, Option<AccountSummary>) {
    let version = probe_cli_version(st, AuthProvider::Codex).await;
    if version.is_empty() {
        return (false, String::new(), false, None);
    }
    let (ready, account) = read_codex_account(st, st.agent.codex_config()).await;
    (true, version, ready, account)
}

async fn probe_agy_core(st: &Arc<State>) -> (bool, String, bool, Option<AccountSummary>) {
    let status_cancel = Cancellation::default();
    let version_fut = async {
        let version = probe_cli_version(st, AuthProvider::Antigravity).await;
        if version.is_empty() {
            status_cancel.cancel();
        }
        version
    };
    let status_fut = run_cli_probe_with_cancel(
        st.agent.command(Cli::Antigravity),
        &["login", "--status"],
        PROBE_TIMEOUT,
        &status_cancel,
    );
    let (version, status_out) = tokio::join!(version_fut, status_fut);
    if version.is_empty() {
        return (false, String::new(), false, None);
    }
    match status_out {
        Ok(out) if out.code == 0 => {
            let text = combine_output(&out.stdout, &out.stderr);
            let account = parse_agy_account_status(&text);
            (true, version, true, account)
        }
        _ => (true, version, false, None),
    }
}

async fn probe_provider_state(st: &Arc<State>, provider: AuthProvider) -> ProviderAuthState {
    let (installed, version, ready, account) = match provider {
        AuthProvider::Codex => probe_codex_core(st).await,
        AuthProvider::Antigravity => probe_agy_core(st).await,
    };
    let login = st.auth.pending_snapshot(provider);
    ProviderAuthState {
        provider,
        installed,
        version,
        ready,
        account,
        login,
    }
}

pub(crate) async fn status_snapshot_async(st: &Arc<State>) -> AuthStatusSnapshot {
    let (codex, antigravity) = tokio::join!(
        probe_provider_state(st, AuthProvider::Codex),
        probe_provider_state(st, AuthProvider::Antigravity),
    );
    let active_tasks = st.active();
    AuthStatusSnapshot {
        updated_at: now(),
        active_tasks,
        can_manage: active_tasks == 0,
        providers: ProvidersAuthMap { codex, antigravity },
    }
}

/// Probes Codex account readiness and summary synchronously for `/system`.
pub(crate) fn probe_codex_account_sync(
    st: &Arc<State>,
    command: Command,
) -> (bool, Option<AccountSummary>) {
    let Ok(rt) = process::runtime() else {
        return (false, None);
    };
    let config = app_server::Config::from_command(&st.dir, command);
    rt.block_on(read_codex_account(st, config))
}

fn resolve_login_mode(
    provider: AuthProvider,
    requested: Option<LoginMode>,
    remote: bool,
) -> Result<LoginMode> {
    match (provider, remote, requested) {
        (AuthProvider::Codex, true, None | Some(LoginMode::DeviceCode)) => {
            Ok(LoginMode::DeviceCode)
        }
        (AuthProvider::Codex, true, Some(LoginMode::Browser)) => {
            bail!("远程调用不支持 Codex 浏览器回调登录，请使用 device_code 模式")
        }
        (AuthProvider::Codex, _, Some(LoginMode::NoBrowser)) => {
            bail!("Codex 不支持 no_browser 登录模式")
        }
        (AuthProvider::Codex, false, None | Some(LoginMode::Browser)) => Ok(LoginMode::Browser),
        (AuthProvider::Codex, false, Some(LoginMode::DeviceCode)) => Ok(LoginMode::DeviceCode),

        (AuthProvider::Antigravity, true, None | Some(LoginMode::NoBrowser)) => {
            Ok(LoginMode::NoBrowser)
        }
        (AuthProvider::Antigravity, true, Some(LoginMode::Browser)) => {
            bail!("远程调用不支持 Antigravity 浏览器回调登录，请使用 no_browser 模式")
        }
        (AuthProvider::Antigravity, _, Some(LoginMode::DeviceCode)) => {
            bail!("Antigravity 不支持 device_code 登录模式")
        }
        (AuthProvider::Antigravity, false, None | Some(LoginMode::Browser)) => {
            Ok(LoginMode::Browser)
        }
        (AuthProvider::Antigravity, false, Some(LoginMode::NoBrowser)) => Ok(LoginMode::NoBrowser),
    }
}

fn validate_single_line_code(raw: &str) -> Result<String> {
    ensure!(
        !raw.contains('\n') && !raw.contains('\r') && !raw.contains('\0'),
        "授权码必须为单行文本"
    );
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "授权码不能为空");
    Ok(trimmed.to_owned())
}

fn ensure_manageable_when_logged_in(st: &State, ready: bool, action: &str) -> Result<()> {
    if ready && st.active() > 0 {
        bail!("当前有运行中的任务，工作台正忙，请等待任务完成或先停止任务后再{action}");
    }
    Ok(())
}

async fn start_codex_login(st: &Arc<State>, mode: LoginMode) -> Result<PendingLogin> {
    let config = st.agent.codex_config();
    let client = st
        .app_servers
        .connect(config)
        .await
        .map_err(|err| match err {
            app_server::Error::NotInstalled => anyhow::anyhow!("未安装 Codex"),
            other => anyhow::anyhow!(other),
        })?;

    // Subscribe to account/* notifications BEFORE starting login so fast/buffered
    // account/login/completed events cannot be missed.
    let mut events = client.subscribe(app_server::Route::Notifications("account/"));
    let params = match mode {
        LoginMode::Browser => json!({ "type": "chatgpt" }),
        LoginMode::DeviceCode => json!({ "type": "chatgptDeviceCode" }),
        LoginMode::NoBrowser => bail!("Codex 不支持 no_browser 登录模式"),
    };
    let result = client
        .request("account/login/start", params, CLI_TIMEOUT)
        .await
        .map_err(|err| anyhow::anyhow!("启动 Codex 登录失败: {err}"))?;

    let login_id = non_empty_string(&result["loginId"]).context("Codex 未返回有效的登录标识")?;
    let (auth_url, verification_url, user_code) = match mode {
        LoginMode::Browser => {
            let auth_url =
                non_empty_string(&result["authUrl"]).context("Codex 未返回浏览器登录链接")?;
            (Some(auth_url), None, None)
        }
        LoginMode::DeviceCode => {
            let verification_url = non_empty_string(&result["verificationUrl"])
                .context("Codex 未返回设备码验证链接")?;
            let user_code =
                non_empty_string(&result["userCode"]).context("Codex 未返回设备验证码")?;
            (None, Some(verification_url), Some(user_code))
        }
        LoginMode::NoBrowser => unreachable!(),
    };

    let pending = PendingLogin {
        login_id: login_id.clone(),
        provider: AuthProvider::Codex,
        mode,
        status: LoginStatus::Pending,
        auth_url,
        verification_url,
        user_code,
        awaiting_code: false,
        started_at: now(),
        error: None,
    };

    let cancel = Cancellation::default();
    let done = DoneSignal::new();
    {
        let mut inner = st.auth.inner.lock().expect("auth state lock poisoned");
        inner.codex = Some(ProviderSession {
            pending: pending.clone(),
            handle: LoginHandle::Codex {
                client: client.clone(),
                cancel: cancel.clone(),
                done: done.clone(),
            },
        });
    }
    st.notify("auth");

    let weak_st = Arc::downgrade(st);
    let watcher_id = login_id.clone();
    let rt = process::runtime()?;
    rt.spawn(async move {
        let _mark_done = MarkDone(done);
        let deadline = tokio::time::sleep(LOGIN_LIFETIME);
        tokio::pin!(deadline);
        loop {
            let event = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = &mut deadline => {
                    let _ = client
                        .request(
                            "account/login/cancel",
                            json!({ "loginId": watcher_id }),
                            CLI_TIMEOUT,
                        )
                        .await;
                    if let Some(st) = weak_st.upgrade() {
                        mark_login_failed(&st, AuthProvider::Codex, &watcher_id, "Codex 登录已超时");
                    }
                    return;
                }
                event = events.recv() => event,
            };
            match event {
                None => {
                    if !cancel.is_cancelled()
                        && let Some(st) = weak_st.upgrade()
                    {
                        mark_login_failed(
                            &st,
                            AuthProvider::Codex,
                            &watcher_id,
                            "Codex App Server 连接已断开",
                        );
                    }
                    return;
                }
                Some(app_server::Event::Notification(message)) => {
                    if message.method != "account/login/completed" {
                        continue;
                    }
                    let notif_id = non_empty_string(&message.params["loginId"]);
                    if notif_id.as_deref().is_some_and(|id| id != watcher_id) {
                        continue;
                    }
                    let Some(st) = weak_st.upgrade() else {
                        return;
                    };
                    if message.params["success"] == true {
                        clear_matching_session(&st, AuthProvider::Codex, &watcher_id);
                        on_auth_changed(&st, AuthProvider::Codex);
                    } else if !cancel.is_cancelled() {
                        let reason = non_empty_string(&message.params["error"])
                            .unwrap_or_else(|| "Codex 登录失败".to_owned());
                        mark_login_failed(&st, AuthProvider::Codex, &watcher_id, &reason);
                    }
                    return;
                }
                Some(app_server::Event::Request { .. }) => {}
            }
        }
    });

    Ok(pending)
}

enum AgyStartSignal {
    Url(String),
    ExitedOk,
    ExitedErr(String),
}

async fn start_agy_login(st: &Arc<State>, mode: LoginMode) -> Result<PendingLogin> {
    let mut cmd = st.agent.command(Cli::Antigravity);
    let stdin_mode = match mode {
        LoginMode::Browser => {
            cmd.arg("login");
            Stdio::null()
        }
        LoginMode::NoBrowser => {
            cmd.args(["login", "--no-browser"]);
            Stdio::piped()
        }
        LoginMode::DeviceCode => bail!("Antigravity 不支持 device_code 登录模式"),
    };

    let login_id = id();
    let started_at = now();
    let cancel = Cancellation::default();
    let done = DoneSignal::new();
    let (spawn_tx, spawn_rx) =
        oneshot::channel::<Result<(Option<ChildStdin>, oneshot::Sender<()>)>>();
    let (ready_tx, ready_rx) = oneshot::channel::<AgyStartSignal>();

    let rt = process::runtime()?;
    let weak_st = Arc::downgrade(st);
    let task_id = login_id.clone();
    let task_cancel = cancel.clone();
    let task_done = done.clone();

    rt.spawn(async move {
        let _mark_done = MarkDone(task_done);
        let spawned = ProcessTree::spawn(cmd, stdin_mode, &task_cancel).await;
        let (
            mut child,
            Pipes {
                stdin,
                stdout,
                stderr,
            },
        ) = match spawned {
            Ok(pair) => pair,
            Err(err) => {
                let mapped = if err
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == ErrorKind::NotFound)
                {
                    anyhow::anyhow!("未安装 Antigravity CLI")
                } else {
                    err.context("启动 Antigravity 登录失败")
                };
                let _ = spawn_tx.send(Err(mapped));
                return;
            }
        };
        let (go_tx, go_rx) = oneshot::channel::<()>();
        if spawn_tx.send(Ok((stdin, go_tx))).is_err() {
            let _ = child.terminate().await;
            return;
        }
        // Wait until the caller registers the session slot before emitting pipe events.
        if go_rx.await.is_err() {
            let _ = child.terminate().await;
            return;
        }
        drive_agy_login_process(
            weak_st,
            task_id,
            mode,
            child,
            stdout,
            stderr,
            task_cancel,
            ready_tx,
        )
        .await;
    });

    let (stdin, go_tx) = spawn_rx.await.context("Antigravity 登录进程启动中断")??;

    let initial = PendingLogin {
        login_id: login_id.clone(),
        provider: AuthProvider::Antigravity,
        mode,
        status: if mode == LoginMode::NoBrowser {
            LoginStatus::Starting
        } else {
            LoginStatus::Pending
        },
        auth_url: None,
        verification_url: None,
        user_code: None,
        awaiting_code: false,
        started_at,
        error: None,
    };

    {
        let mut inner = st.auth.inner.lock().expect("auth state lock poisoned");
        inner.antigravity = Some(ProviderSession {
            pending: initial.clone(),
            handle: LoginHandle::Antigravity {
                stdin,
                cancel: cancel.clone(),
                done: done.clone(),
            },
        });
    }
    let _ = go_tx.send(());

    let wait = if mode == LoginMode::NoBrowser {
        AGY_URL_WAIT
    } else {
        AGY_BROWSER_SNIFF
    };
    let snapshot_or = |fallback| {
        st.auth
            .pending_snapshot(AuthProvider::Antigravity)
            .filter(|p| p.login_id == login_id)
            .unwrap_or(fallback)
    };
    match timeout(wait, ready_rx).await {
        Ok(Ok(AgyStartSignal::Url(url))) => {
            let fallback = if mode == LoginMode::NoBrowser {
                PendingLogin {
                    status: LoginStatus::Succeeded,
                    auth_url: Some(url),
                    ..initial
                }
            } else {
                initial
            };
            Ok(snapshot_or(fallback))
        }
        Ok(Ok(AgyStartSignal::ExitedOk)) => Ok(PendingLogin {
            status: LoginStatus::Succeeded,
            ..initial
        }),
        Ok(Ok(AgyStartSignal::ExitedErr(msg))) => bail!("Antigravity 登录失败: {msg}"),
        Ok(Err(_)) => bail!("已取消 Antigravity 登录"),
        Err(_) if mode == LoginMode::NoBrowser => {
            cancel.cancel();
            clear_matching_session(st, AuthProvider::Antigravity, &login_id);
            done.wait_async(CANCEL_WAIT).await;
            bail!("等待 Antigravity 登录链接超时");
        }
        Err(_) => {
            st.notify("auth");
            Ok(snapshot_or(initial))
        }
    }
}

async fn drive_agy_login_process(
    weak_st: Weak<State>,
    login_id: String,
    mode: LoginMode,
    child: ProcessTree,
    mut stdout: tokio::process::ChildStdout,
    mut stderr: tokio::process::ChildStderr,
    cancel: Cancellation,
    ready_tx: oneshot::Sender<AgyStartSignal>,
) {
    let mut ready_tx = Some(ready_tx);
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    let mut url_found = false;

    let read_pipes = async {
        let mut out_chunk = [0u8; 4096];
        let mut err_chunk = [0u8; 4096];
        let mut out_open = true;
        let mut err_open = true;
        let mut pending_url: Option<String> = None;
        let mut debounce_until: Option<Instant> = None;

        while out_open || err_open {
            enum Step {
                Stdout(std::io::Result<usize>),
                Stderr(std::io::Result<usize>),
                Debounce,
            }
            let step = tokio::select! {
                n = stdout.read(&mut out_chunk), if out_open => Step::Stdout(n),
                n = stderr.read(&mut err_chunk), if err_open => Step::Stderr(n),
                _ = async {
                    if let Some(deadline) = debounce_until {
                        tokio::time::sleep_until(deadline).await;
                    }
                }, if debounce_until.is_some() => Step::Debounce,
            };
            match step {
                Step::Stdout(res) => {
                    let n = res?;
                    if n == 0 {
                        out_open = false;
                    } else {
                        push_bounded(&mut out_buf, &out_chunk[..n]);
                    }
                }
                Step::Stderr(res) => {
                    let n = res?;
                    if n == 0 {
                        err_open = false;
                    } else {
                        push_bounded(&mut err_buf, &err_chunk[..n]);
                    }
                }
                Step::Debounce => {
                    debounce_until = None;
                    if !url_found && let Some(url) = pending_url.take() {
                        url_found = true;
                        publish_agy_url(&weak_st, &login_id, mode, url, &mut ready_tx);
                    }
                    continue;
                }
            }

            if !url_found {
                let mut complete = None;
                let mut partial = None;
                for buf in [&out_buf, &err_buf] {
                    match scan_url(&String::from_utf8_lossy(buf)) {
                        UrlScan::Complete(u) => {
                            complete = Some(u);
                            break;
                        }
                        UrlScan::MaybePartial(u) if partial.is_none() => {
                            partial = Some(u);
                        }
                        _ => {}
                    }
                }
                if let Some(url) = complete {
                    url_found = true;
                    pending_url = None;
                    debounce_until = None;
                    publish_agy_url(&weak_st, &login_id, mode, url, &mut ready_tx);
                } else if let Some(url) = partial {
                    pending_url = Some(url);
                    debounce_until = Some(Instant::now() + URL_DEBOUNCE);
                }
            }
        }
        if !url_found && let Some(url) = pending_url.take() {
            publish_agy_url(&weak_st, &login_id, mode, url, &mut ready_tx);
        }
        anyhow::Ok(())
    };

    let Ok(outcome) = timeout(LOGIN_LIFETIME, child.finish(&cancel, read_pipes)).await else {
        cancel.cancel();
        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(AgyStartSignal::ExitedErr(
                "Antigravity 登录已超时".to_owned(),
            ));
        }
        if let Some(st) = weak_st.upgrade() {
            mark_login_failed(
                &st,
                AuthProvider::Antigravity,
                &login_id,
                "Antigravity 登录已超时",
            );
        }
        return;
    };

    if cancel.is_cancelled() {
        return;
    }

    let msg = match outcome {
        Ok((status, ())) if status.success() => {
            if let Some(st) = weak_st.upgrade() {
                clear_matching_session(&st, AuthProvider::Antigravity, &login_id);
                on_auth_changed(&st, AuthProvider::Antigravity);
            }
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(AgyStartSignal::ExitedOk);
            }
            return;
        }
        Ok((status, ())) => failure_summary(&out_buf, &err_buf, status.code()),
        Err(err) => format!("{err:#}"),
    };
    if let Some(tx) = ready_tx.take() {
        if let Some(st) = weak_st.upgrade() {
            clear_matching_session(&st, AuthProvider::Antigravity, &login_id);
        }
        let _ = tx.send(AgyStartSignal::ExitedErr(msg));
    } else if let Some(st) = weak_st.upgrade() {
        mark_login_failed(&st, AuthProvider::Antigravity, &login_id, &msg);
    }
}

fn publish_agy_url(
    weak_st: &Weak<State>,
    login_id: &str,
    mode: LoginMode,
    url: String,
    ready_tx: &mut Option<oneshot::Sender<AgyStartSignal>>,
) {
    if let Some(st) = weak_st.upgrade() {
        let updated = {
            let mut inner = st.auth.inner.lock().expect("auth state lock poisoned");
            if let Some(session) = inner.antigravity.as_mut()
                && session.pending.login_id == login_id
                && matches!(
                    session.pending.status,
                    LoginStatus::Starting | LoginStatus::Pending
                )
            {
                session.pending.auth_url = Some(url.clone());
                if mode == LoginMode::NoBrowser && session.pending.status == LoginStatus::Starting {
                    session.pending.status = LoginStatus::Pending;
                    session.pending.awaiting_code = true;
                }
                true
            } else {
                false
            }
        };
        if updated {
            st.notify("auth");
        }
    }
    if let Some(tx) = ready_tx.take() {
        let _ = tx.send(AgyStartSignal::Url(url));
    }
}

fn clear_matching_session(st: &State, provider: AuthProvider, login_id: &str) {
    let mut inner = st.auth.inner.lock().expect("auth state lock poisoned");
    let slot = inner.slot_mut(provider);
    if slot
        .as_ref()
        .is_some_and(|session| session.pending.login_id == login_id)
    {
        *slot = None;
    }
}

fn mark_login_failed(st: &State, provider: AuthProvider, login_id: &str, reason: &str) {
    let updated = {
        let mut inner = st.auth.inner.lock().expect("auth state lock poisoned");
        let slot = inner.slot_mut(provider);
        if let Some(session) = slot.as_mut()
            && session.pending.login_id == login_id
            && session.pending.is_active()
        {
            session.pending.status = LoginStatus::Failed;
            session.pending.awaiting_code = false;
            session.pending.auth_url = None;
            session.pending.verification_url = None;
            session.pending.user_code = None;
            session.pending.error = Some(reason.to_owned());
            session.handle = LoginHandle::Terminal;
            true
        } else {
            false
        }
    };
    if updated {
        st.notify("auth");
    }
}

async fn acquire_manageable_op<'a>(
    st: &'a Arc<State>,
    provider: AuthProvider,
    action: &str,
) -> Result<tokio::sync::MutexGuard<'a, ()>> {
    ensure!(
        !probe_cli_version(st, provider).await.is_empty(),
        "未安装 {} CLI",
        provider.display_name()
    );
    let precheck_ready = if st.active() > 0 {
        let ready = probe_provider_ready(st, provider).await;
        ensure_manageable_when_logged_in(st, ready, action)?;
        Some(ready)
    } else {
        None
    };

    st.auth.signal_cancel(provider, None);
    let (op, waited) = match st.auth.op_lock(provider).try_lock() {
        Ok(guard) => (guard, false),
        Err(_) => (st.auth.op_lock(provider).lock().await, true),
    };
    if waited {
        ensure!(
            !probe_cli_version(st, provider).await.is_empty(),
            "未安装 {} CLI",
            provider.display_name()
        );
        if st.active() > 0 {
            let ready = probe_provider_ready(st, provider).await;
            ensure_manageable_when_logged_in(st, ready, action)?;
        }
    } else if st.active() > 0 {
        let ready = match precheck_ready {
            Some(ready) => ready,
            None => probe_provider_ready(st, provider).await,
        };
        ensure_manageable_when_logged_in(st, ready, action)?;
    }

    if let Some(previous) = st.auth.take_session(provider, None) {
        finish_cancelled_session(previous).await;
    }
    Ok(op)
}

async fn start_login_async(
    st: &Arc<State>,
    body: &Value,
    device: Option<&str>,
) -> Result<PendingLogin> {
    let provider = AuthProvider::try_from(field(body, "provider")?)?;
    let requested_mode = match body.get("mode") {
        Some(value) if !value.is_null() => Some(LoginMode::try_from(
            value.as_str().context("字段 mode 类型无效")?,
        )?),
        _ => match body.get("method") {
            Some(value) if !value.is_null() => Some(LoginMode::try_from(
                value.as_str().context("字段 method 类型无效")?,
            )?),
            _ => None,
        },
    };
    if let Some(switch_val) = body.get("switchAccount")
        && !switch_val.is_null()
    {
        ensure!(switch_val.is_boolean(), "字段 switchAccount 类型无效");
    }
    let mode = resolve_login_mode(provider, requested_mode, device.is_some())?;
    let _op = acquire_manageable_op(st, provider, "切换账号").await?;

    match provider {
        AuthProvider::Codex => start_codex_login(st, mode).await,
        AuthProvider::Antigravity => start_agy_login(st, mode).await,
    }
}

async fn submit_login_async(st: &Arc<State>, body: &Value) -> Result<PendingLogin> {
    let provider = AuthProvider::try_from(field(body, "provider")?)?;
    ensure!(
        provider == AuthProvider::Antigravity,
        "仅 Antigravity 无浏览器登录支持提交授权码"
    );
    let requested_id = match body.get("loginId") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let id = value.as_str().context("字段 loginId 类型无效")?.trim();
            ensure!(!id.is_empty(), "缺少字段 loginId");
            Some(id.to_owned())
        }
    };
    let code = validate_single_line_code(field(body, "code")?)?;

    let (mut stdin, pending, login_id) = {
        let mut inner = st.auth.inner.lock().expect("auth state lock poisoned");
        let session = inner
            .antigravity
            .as_mut()
            .filter(|s| {
                requested_id
                    .as_deref()
                    .is_none_or(|wanted| s.pending.login_id == wanted)
            })
            .context("登录会话不存在或已失效")?;
        ensure!(
            session.pending.mode == LoginMode::NoBrowser
                && session.pending.status == LoginStatus::Pending
                && session.pending.awaiting_code,
            "当前登录状态不支持提交授权码"
        );
        let stdin = match &mut session.handle {
            LoginHandle::Antigravity { stdin, .. } => {
                stdin.take().context("授权码已提交或登录输入通道已关闭")?
            }
            _ => bail!("登录输入通道已关闭"),
        };
        session.pending.status = LoginStatus::Submitting;
        session.pending.awaiting_code = false;
        session.pending.error = None;
        let id = session.pending.login_id.clone();
        (stdin, session.pending.clone(), id)
    };
    st.notify("auth");

    let line = format!("{code}\n");
    if let Err(err) = async {
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await
    }
    .await
    {
        let reason = format!("提交授权码失败: {err}");
        mark_login_failed(st, AuthProvider::Antigravity, &login_id, &reason);
        bail!("{reason}");
    }
    drop(stdin);
    Ok(pending)
}

async fn cancel_login_async(st: &Arc<State>, body: &Value) -> Result<AuthStatusSnapshot> {
    let provider = AuthProvider::try_from(field(body, "provider")?)?;
    let requested_id = match body.get("loginId") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let id = value.as_str().context("字段 loginId 类型无效")?.trim();
            ensure!(!id.is_empty(), "字段 loginId 无效");
            Some(id.to_owned())
        }
    };

    st.auth.signal_cancel(provider, requested_id.as_deref());
    let _op = st.auth.op_lock(provider).lock().await;
    if let Some(session) = st.auth.take_session(provider, requested_id.as_deref()) {
        finish_cancelled_session(session).await;
    } else if provider == AuthProvider::Codex
        && let Some(login_id) = requested_id.as_deref()
        && let Ok(client) = st.app_servers.connect(st.agent.codex_config()).await
    {
        let _ = client
            .request(
                "account/login/cancel",
                json!({ "loginId": login_id }),
                CLI_TIMEOUT,
            )
            .await;
    }
    st.notify("auth");
    Ok(status_snapshot_async(st).await)
}

async fn logout_async(st: &Arc<State>, body: &Value) -> Result<AuthStatusSnapshot> {
    let provider = AuthProvider::try_from(field(body, "provider")?)?;
    let _op = acquire_manageable_op(st, provider, "退出登录").await?;

    match provider {
        AuthProvider::Codex => {
            let client = st
                .app_servers
                .connect(st.agent.codex_config())
                .await
                .map_err(|err| match err {
                    app_server::Error::NotInstalled => anyhow::anyhow!("未安装 Codex"),
                    other => anyhow::anyhow!(other),
                })?;
            client
                .request("account/logout", Value::Null, CLI_TIMEOUT)
                .await
                .map_err(|err| anyhow::anyhow!("Codex 退出登录失败: {err}"))?;
        }
        AuthProvider::Antigravity => {
            let out = run_cli_probe(st.agent.command(Cli::Antigravity), &["logout"], CLI_TIMEOUT)
                .await
                .map_err(|err| {
                    if err
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == ErrorKind::NotFound)
                    {
                        anyhow::anyhow!("未安装 Antigravity CLI")
                    } else {
                        err.context("Antigravity 退出登录失败")
                    }
                })?;
            if out.code != 0 {
                let reason = failure_summary(&out.stdout, out.stderr.as_bytes(), Some(out.code));
                bail!("Antigravity 退出登录失败: {reason}");
            }
        }
    }

    on_auth_changed(st, provider);
    Ok(status_snapshot_async(st).await)
}

pub(crate) async fn request_async(
    st: &Arc<State>,
    route: &str,
    body: &Value,
    device: Option<&str>,
) -> Result<Value> {
    match route {
        "/auth/status" => Ok(serde_json::to_value(status_snapshot_async(st).await)?),
        "/auth/login/start" => Ok(serde_json::to_value(
            start_login_async(st, body, device).await?,
        )?),
        "/auth/login/submit" | "/auth/login/submit-code" => {
            Ok(serde_json::to_value(submit_login_async(st, body).await?)?)
        }
        CANCEL_ROUTE => Ok(serde_json::to_value(cancel_login_async(st, body).await?)?),
        "/auth/logout" => Ok(serde_json::to_value(logout_async(st, body).await?)?),
        _ => bail!("不支持的认证路由 {route}"),
    }
}

pub(crate) fn request(
    st: &Arc<State>,
    route: &str,
    body: &Value,
    device: Option<&str>,
) -> Result<Value> {
    process::runtime()?.block_on(request_async(st, route, body, device))
}
