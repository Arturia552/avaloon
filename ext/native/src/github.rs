//! Read-only GitHub (`github.com`) REST API client, credential resolution, and route dispatcher.

use crate::{
    handoff::normalize_git_origin,
    project::git,
    state::{State, field, now},
};
use anyhow::{Context, Result, bail, ensure};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    io::{ErrorKind, Read},
    path::Path,
    process::{Command, Stdio},
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};
use url::Url;

pub(crate) const CONFIG_TOPIC: &str = "github-auth";

pub(crate) const AUTH_STATUS_ROUTE: &str = "/github/auth/status";
pub(crate) const AUTH_CONFIG_ROUTE: &str = "/github/auth/config";
pub(crate) const REPO_ROUTE: &str = "/github/repo";
pub(crate) const PULLS_ROUTE: &str = "/github/pulls";
pub(crate) const PULL_DETAIL_ROUTE: &str = "/github/pull-detail";
pub(crate) const ISSUES_ROUTE: &str = "/github/issues";
pub(crate) const ISSUE_DETAIL_ROUTE: &str = "/github/issue-detail";
pub(crate) const BRANCH_STATUS_ROUTE: &str = "/github/branch-status";

const GITHUB_API_BASE: &str = "https://api.github.com";
const USER_AGENT: &str = concat!("Avaloon/", env!("CARGO_PKG_VERSION"));
const API_VERSION: &str = "2022-11-28";

/// Connect timeout for GitHub REST API requests.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Total timeout for a single GitHub REST API request.
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum accepted HTTP response body size (8 MiB) to bound memory use.
const MAX_API_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum accepted error response body size (64 KiB).
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Maximum wall-clock wait for `gh auth token --hostname github.com`.
const GH_CLI_TIMEOUT: Duration = Duration::from_secs(4);
/// Polling interval while waiting for `gh` child process exit.
const GH_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Maximum stdout/stderr bytes captured from `gh`.
const GH_MAX_CAPTURE_BYTES: usize = 8 * 1024;
/// Maximum accepted PAT length.
const MAX_TOKEN_LEN: usize = 512;

/// In-memory TTL for `gh` CLI credential probe results.
const GH_PROBE_CACHE_TTL: Duration = Duration::from_secs(60);
/// In-memory TTL for `/github/auth/status` validation responses.
const AUTH_STATUS_CACHE_TTL: Duration = Duration::from_secs(60);
/// In-memory TTL for repository metadata (`default_branch`).
const REPO_META_CACHE_TTL: Duration = Duration::from_secs(300);
/// In-memory TTL for PR/Issue list responses.
const LIST_CACHE_TTL: Duration = Duration::from_secs(60);
/// In-memory TTL for PR/Issue detail and branch-status responses.
const DETAIL_CACHE_TTL: Duration = Duration::from_secs(45);
/// Upper bound on cached JSON API response entries per `State`.
const MAX_RESPONSE_CACHE_ENTRIES: usize = 128;

const DEFAULT_PER_PAGE: u64 = 30;
const MAX_PER_PAGE: u64 = 100;

/// Returns whether `route` is handled by the GitHub module.
pub(crate) fn is_route(route: &str) -> bool {
    matches!(
        route,
        AUTH_STATUS_ROUTE
            | AUTH_CONFIG_ROUTE
            | REPO_ROUTE
            | PULLS_ROUTE
            | PULL_DETAIL_ROUTE
            | ISSUES_ROUTE
            | ISSUE_DETAIL_ROUTE
            | BRANCH_STATUS_ROUTE
    )
}

/// Returns whether `route` is a read-only GitHub route safe to replay after reconnect.
pub(crate) fn is_replayable_route(route: &str) -> bool {
    matches!(
        route,
        AUTH_STATUS_ROUTE
            | REPO_ROUTE
            | PULLS_ROUTE
            | PULL_DETAIL_ROUTE
            | ISSUES_ROUTE
            | ISSUE_DETAIL_ROUTE
            | BRANCH_STATUS_ROUTE
    )
}

/// Returns whether `route` manages global host GitHub authentication without requiring a `root`.
pub(crate) fn is_auth_route(route: &str) -> bool {
    matches!(route, AUTH_STATUS_ROUTE | AUTH_CONFIG_ROUTE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CachePolicy {
    UseCache,
    ForceRefresh,
}

impl CachePolicy {
    const fn from_force_refresh(force: bool) -> Self {
        if force {
            Self::ForceRefresh
        } else {
            Self::UseCache
        }
    }
}

/// Redacted credential wrapper so plaintext tokens never leak into `Debug` logs or errors.
#[derive(Clone, PartialEq, Eq)]
struct SecretToken(String);

impl SecretToken {
    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken([REDACTED])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum GitHubAuthSource {
    Pat,
    GhCli,
    Anonymous,
}

impl GitHubAuthSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pat => "pat",
            Self::GhCli => "gh_cli",
            Self::Anonymous => "anonymous",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubUser {
    login: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    html_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubActor {
    login: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    html_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubLabel {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubRateLimit {
    limit: u64,
    remaining: u64,
    reset_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubAuthStatus {
    source: GitHubAuthSource,
    has_pat: bool,
    gh_available: bool,
    gh_logged_in: bool,
    authenticated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<GitHubUser>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit: Option<GitHubRateLimit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubRemoteRef {
    name: String,
    owner: String,
    repo: String,
    html_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubRepoResponse {
    connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    html_url: Option<String>,
    remotes: Vec<GitHubRemoteRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_branch: Option<String>,
    auth_source: GitHubAuthSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubRepoSummary {
    remote_name: String,
    owner: String,
    repo: String,
    html_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_branch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubPullSummary {
    number: u64,
    title: String,
    state: String,
    draft: bool,
    merged: bool,
    author: GitHubActor,
    head_ref: String,
    base_ref: String,
    head_sha: String,
    comments_count: u64,
    created_at: String,
    updated_at: String,
    html_url: String,
    labels: Vec<GitHubLabel>,
    quote_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubPullDetail {
    #[serde(flatten)]
    summary: GitHubPullSummary,
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    merged_at: Option<String>,
    review_comments_count: u64,
    commits_count: u64,
    additions: u64,
    deletions: u64,
    changed_files: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    mergeable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mergeable_state: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum GitHubChecksOverall {
    Success,
    Failure,
    Pending,
    Neutral,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubCheckItem {
    name: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    conclusion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    html_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completed_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubChecksSummary {
    overall: GitHubChecksOverall,
    total: usize,
    passed: usize,
    failed: usize,
    pending: usize,
    items: Vec<GitHubCheckItem>,
}

impl GitHubChecksSummary {
    fn empty() -> Self {
        Self {
            overall: GitHubChecksOverall::None,
            total: 0,
            passed: 0,
            failed: 0,
            pending: 0,
            items: Vec::new(),
        }
    }

    fn from_items(items: Vec<GitHubCheckItem>) -> Self {
        let mut passed = 0usize;
        let mut failed = 0usize;
        let mut pending = 0usize;
        for item in &items {
            if item.status != "completed" {
                pending += 1;
            } else if item.conclusion.as_deref() == Some("success") {
                passed += 1;
            } else if is_failed_check(item) {
                failed += 1;
            }
        }
        let total = items.len();
        let overall = if total == 0 {
            GitHubChecksOverall::None
        } else if failed > 0 {
            GitHubChecksOverall::Failure
        } else if pending > 0 {
            GitHubChecksOverall::Pending
        } else if passed > 0 {
            GitHubChecksOverall::Success
        } else {
            GitHubChecksOverall::Neutral
        };
        Self {
            overall,
            total,
            passed,
            failed,
            pending,
            items,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum GitHubPullCommentKind {
    Comment,
    Review,
    ReviewComment,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubPullComment {
    id: u64,
    kind: GitHubPullCommentKind,
    author: GitHubActor,
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<u64>,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    html_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubPullFile {
    filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_filename: Option<String>,
    status: String,
    additions: u64,
    deletions: u64,
    changes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubPullsResponse {
    repo: GitHubRepoSummary,
    items: Vec<GitHubPullSummary>,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit: Option<GitHubRateLimit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubPullDetailResponse {
    pull: GitHubPullDetail,
    checks: GitHubChecksSummary,
    comments: Vec<GitHubPullComment>,
    files: Vec<GitHubPullFile>,
    quote_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit: Option<GitHubRateLimit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubIssueSummary {
    number: u64,
    title: String,
    state: String,
    author: GitHubActor,
    comments_count: u64,
    created_at: String,
    updated_at: String,
    html_url: String,
    labels: Vec<GitHubLabel>,
    assignees: Vec<GitHubActor>,
    quote_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubIssueDetail {
    #[serde(flatten)]
    summary: GitHubIssueSummary,
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    state_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubIssueComment {
    id: u64,
    author: GitHubActor,
    body: String,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    html_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubIssuesResponse {
    repo: GitHubRepoSummary,
    items: Vec<GitHubIssueSummary>,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit: Option<GitHubRateLimit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubIssueDetailResponse {
    issue: GitHubIssueDetail,
    comments: Vec<GitHubIssueComment>,
    quote_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit: Option<GitHubRateLimit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubBranchStatusResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    open_pull: Option<GitHubPullSummary>,
    checks: GitHubChecksSummary,
    new_pr_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit: Option<GitHubRateLimit>,
}

#[derive(Clone, Debug)]
struct GhProbeResult {
    available: bool,
    logged_in: bool,
    token: Option<SecretToken>,
}

struct TimedEntry<T> {
    value: T,
    expires_at: Instant,
}

#[derive(Default)]
struct GitHubCacheInner {
    gh_probe: Option<TimedEntry<GhProbeResult>>,
    auth_status: Option<(String, TimedEntry<GitHubAuthStatus>)>,
    default_branches: HashMap<String, TimedEntry<Option<String>>>,
    responses: HashMap<String, TimedEntry<Value>>,
}

/// Per-`State` short-lived in-memory cache for GitHub credentials and read-only API responses.
#[derive(Default)]
pub(crate) struct GitHubCache {
    inner: Mutex<GitHubCacheInner>,
}

impl fmt::Debug for GitHubCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubCache").finish_non_exhaustive()
    }
}

impl GitHubCache {
    /// Creates an empty GitHub in-memory cache.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn invalidate_all(&self) {
        let mut inner = self.inner.lock().expect("github cache lock poisoned");
        inner.gh_probe = None;
        inner.auth_status = None;
        inner.default_branches.clear();
        inner.responses.clear();
    }

    fn invalidate_gh_probe(&self) {
        let mut inner = self.inner.lock().expect("github cache lock poisoned");
        inner.gh_probe = None;
        inner.auth_status = None;
    }

    fn get_gh_probe(&self) -> Option<GhProbeResult> {
        let inner = self.inner.lock().expect("github cache lock poisoned");
        let entry = inner.gh_probe.as_ref()?;
        (Instant::now() < entry.expires_at).then(|| entry.value.clone())
    }

    fn set_gh_probe(&self, value: GhProbeResult) {
        let mut inner = self.inner.lock().expect("github cache lock poisoned");
        inner.gh_probe = Some(TimedEntry {
            value,
            expires_at: Instant::now() + GH_PROBE_CACHE_TTL,
        });
    }

    fn get_auth_status(&self, key: &str) -> Option<GitHubAuthStatus> {
        let inner = self.inner.lock().expect("github cache lock poisoned");
        let (cached_key, entry) = inner.auth_status.as_ref()?;
        (cached_key == key && Instant::now() < entry.expires_at).then(|| entry.value.clone())
    }

    fn set_auth_status(&self, key: String, value: GitHubAuthStatus) {
        let mut inner = self.inner.lock().expect("github cache lock poisoned");
        inner.auth_status = Some((
            key,
            TimedEntry {
                value,
                expires_at: Instant::now() + AUTH_STATUS_CACHE_TTL,
            },
        ));
    }

    fn get_default_branch(&self, key: &str) -> Option<Option<String>> {
        let inner = self.inner.lock().expect("github cache lock poisoned");
        let entry = inner.default_branches.get(key)?;
        (Instant::now() < entry.expires_at).then(|| entry.value.clone())
    }

    fn set_default_branch(&self, key: String, branch: Option<String>) {
        let mut inner = self.inner.lock().expect("github cache lock poisoned");
        let now_instant = Instant::now();
        if inner.default_branches.len() >= MAX_RESPONSE_CACHE_ENTRIES {
            inner
                .default_branches
                .retain(|_, entry| now_instant < entry.expires_at);
            if inner.default_branches.len() >= MAX_RESPONSE_CACHE_ENTRIES
                && let Some(oldest) = inner
                    .default_branches
                    .iter()
                    .min_by_key(|(_, entry)| entry.expires_at)
                    .map(|(k, _)| k.clone())
            {
                inner.default_branches.remove(&oldest);
            }
        }
        inner.default_branches.insert(
            key,
            TimedEntry {
                value: branch,
                expires_at: now_instant + REPO_META_CACHE_TTL,
            },
        );
    }

    fn get_response(&self, key: &str) -> Option<Value> {
        let inner = self.inner.lock().expect("github cache lock poisoned");
        let entry = inner.responses.get(key)?;
        (Instant::now() < entry.expires_at).then(|| entry.value.clone())
    }

    fn set_response(&self, key: String, value: Value, ttl: Duration) {
        let mut inner = self.inner.lock().expect("github cache lock poisoned");
        let now_instant = Instant::now();
        if inner.responses.len() >= MAX_RESPONSE_CACHE_ENTRIES {
            inner
                .responses
                .retain(|_, entry| now_instant < entry.expires_at);
            if inner.responses.len() >= MAX_RESPONSE_CACHE_ENTRIES
                && let Some(oldest) = inner
                    .responses
                    .iter()
                    .min_by_key(|(_, entry)| entry.expires_at)
                    .map(|(k, _)| k.clone())
            {
                inner.responses.remove(&oldest);
            }
        }
        inner.responses.insert(
            key,
            TimedEntry {
                value,
                expires_at: now_instant + ttl,
            },
        );
    }
}

#[derive(Clone, Debug)]
struct ResolvedCredential {
    source: GitHubAuthSource,
    token: Option<SecretToken>,
    fingerprint: String,
}

#[derive(Debug)]
struct ApiResponse {
    json: Value,
    rate_limit: Option<GitHubRateLimit>,
    has_next_page: bool,
}

#[derive(Debug)]
struct ApiError {
    status: Option<u16>,
    rate_limited: bool,
    rate_limit: Option<GitHubRateLimit>,
    message: String,
}

impl ApiError {
    fn into_anyhow(self) -> anyhow::Error {
        anyhow::anyhow!("{}", self.message)
    }
}

fn read_stored_pat_in(db: &Connection) -> Result<Option<SecretToken>> {
    let raw: Option<String> = db
        .query_row("SELECT pat FROM github_config WHERE id=1", [], |r| r.get(0))
        .optional()?;
    Ok(raw
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(SecretToken))
}

fn save_stored_pat(st: &State, pat: &str) -> Result<()> {
    let updated_at = now();
    st.write(CONFIG_TOPIC, |db| {
        db.execute(
            "INSERT INTO github_config(id, pat, updated_at) VALUES(1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET pat = excluded.pat, updated_at = excluded.updated_at",
            params![pat, updated_at],
        )?;
        Ok(())
    })
}

fn credential_fingerprint(source: GitHubAuthSource, token: Option<&SecretToken>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source.as_str().as_bytes());
    hasher.update(b"\n");
    if let Some(tok) = token {
        hasher.update(tok.expose().as_bytes());
    }
    hex::encode(&hasher.finalize()[..12])
}

fn sanitize_token(raw: &str) -> Option<SecretToken> {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if line.len() > MAX_TOKEN_LEN
        || line
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    Some(SecretToken(line.to_owned()))
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = reader.by_ref().take(max_bytes as u64).read_to_end(&mut buf);
    buf
}

fn probe_gh_cli_uncached() -> GhProbeResult {
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "token", "--hostname", "github.com"])
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return GhProbeResult {
                available: false,
                logged_in: false,
                token: None,
            };
        }
        Err(_) => {
            return GhProbeResult {
                available: false,
                logged_in: false,
                token: None,
            };
        }
    };

    let (out_tx, out_rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        let _ = std::thread::Builder::new()
            .name("gh-stdout".into())
            .spawn(move || {
                let _ = out_tx.send(read_bounded(stdout, GH_MAX_CAPTURE_BYTES));
            });
    }
    if let Some(stderr) = child.stderr.take() {
        let _ = std::thread::Builder::new()
            .name("gh-stderr".into())
            .spawn(move || {
                let _ = read_bounded(stderr, GH_MAX_CAPTURE_BYTES);
            });
    }

    let deadline = Instant::now() + GH_CLI_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(GH_POLL_INTERVAL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let Some(status) = status else {
        return GhProbeResult {
            available: true,
            logged_in: false,
            token: None,
        };
    };

    let stdout_bytes = out_rx
        .recv_timeout(Duration::from_millis(500))
        .unwrap_or_default();
    if !status.success() {
        return GhProbeResult {
            available: true,
            logged_in: false,
            token: None,
        };
    }

    let stdout_text = String::from_utf8_lossy(&stdout_bytes);
    match sanitize_token(&stdout_text) {
        Some(token) => GhProbeResult {
            available: true,
            logged_in: true,
            token: Some(token),
        },
        None => GhProbeResult {
            available: true,
            logged_in: false,
            token: None,
        },
    }
}

fn probe_gh_cli(st: &State, policy: CachePolicy) -> GhProbeResult {
    if policy == CachePolicy::UseCache
        && let Some(cached) = st.github.get_gh_probe()
    {
        return cached;
    }
    let probed = probe_gh_cli_uncached();
    st.github.set_gh_probe(probed.clone());
    probed
}

fn resolve_credential(st: &State, policy: CachePolicy) -> Result<ResolvedCredential> {
    if let Some(pat) = st.read_snapshot(read_stored_pat_in)? {
        let fingerprint = credential_fingerprint(GitHubAuthSource::Pat, Some(&pat));
        return Ok(ResolvedCredential {
            source: GitHubAuthSource::Pat,
            token: Some(pat),
            fingerprint,
        });
    }
    let gh = probe_gh_cli(st, policy);
    if gh.logged_in
        && let Some(token) = gh.token
    {
        let fingerprint = credential_fingerprint(GitHubAuthSource::GhCli, Some(&token));
        return Ok(ResolvedCredential {
            source: GitHubAuthSource::GhCli,
            token: Some(token),
            fingerprint,
        });
    }
    let fingerprint = credential_fingerprint(GitHubAuthSource::Anonymous, None);
    Ok(ResolvedCredential {
        source: GitHubAuthSource::Anonymous,
        token: None,
        fingerprint,
    })
}

fn build_http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .https_only(true)
        .redirects(3)
        .timeout_connect(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_REQUEST_TIMEOUT)
        .build()
}

fn build_api_url(segments: &[&str], query: &[(&str, &str)]) -> Result<Url> {
    let mut url = Url::parse(GITHUB_API_BASE).expect("static GitHub API URL is valid");
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|()| anyhow::anyhow!("无法构造 GitHub API 路径"))?;
        for seg in segments {
            ensure!(!seg.is_empty(), "GitHub API 路径段不能为空");
            path.push(seg);
        }
    }
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in query {
            pairs.append_pair(k, v);
        }
    }
    Ok(url)
}

fn parse_rate_limit(resp: &ureq::Response) -> Option<GitHubRateLimit> {
    let limit = resp.header("X-RateLimit-Limit")?.trim().parse::<u64>().ok()?;
    let remaining = resp
        .header("X-RateLimit-Remaining")?
        .trim()
        .parse::<u64>()
        .ok()?;
    let reset_secs = resp.header("X-RateLimit-Reset")?.trim().parse::<i64>().ok()?;
    let reset_at = reset_secs.checked_mul(1000)?;
    Some(GitHubRateLimit {
        limit,
        remaining,
        reset_at,
    })
}

fn has_next_link(resp: &ureq::Response) -> bool {
    resp.header("Link").is_some_and(|link| {
        link.split(',')
            .any(|part| part.contains("rel=\"next\"") || part.contains("rel='next'"))
    })
}

fn format_rate_limit_reset(reset_at_ms: i64) -> String {
    let now_ms = now();
    let countdown = if reset_at_ms > now_ms {
        let diff_secs = ((reset_at_ms - now_ms) / 1000).max(1);
        if diff_secs < 60 {
            format!("{diff_secs} 秒后")
        } else {
            let mins = (diff_secs + 59) / 60;
            format!("{mins} 分钟后")
        }
    } else {
        "即将".to_owned()
    };
    match Timestamp::from_millisecond(reset_at_ms) {
        Ok(ts) => format!("{countdown}（重置时间 {ts}）"),
        Err(_) => countdown,
    }
}

fn format_rate_limit_error(
    source: GitHubAuthSource,
    rate_limit: Option<GitHubRateLimit>,
    retry_after_secs: Option<u64>,
) -> String {
    let reset_hint = if let Some(rl) = rate_limit {
        format!("配额将于 {} 重置", format_rate_limit_reset(rl.reset_at))
    } else if let Some(secs) = retry_after_secs {
        format!("请于 {secs} 秒后重试")
    } else {
        "请稍后重试".to_owned()
    };
    let auth_hint = if source == GitHubAuthSource::Anonymous {
        "；当前为匿名访问（每小时限 60 次），建议配置 PAT 或登录本机 gh CLI"
    } else {
        ""
    };
    format!("GitHub API 触发限流（{reset_hint}{auth_hint}）")
}

fn read_json_body(resp: ureq::Response, limit: usize) -> Result<Value> {
    let mut bytes = Vec::new();
    resp.into_reader()
        .take((limit as u64) + 1)
        .read_to_end(&mut bytes)
        .context("读取 GitHub API 响应失败")?;
    ensure!(bytes.len() <= limit, "GitHub API 响应体积超出上限");
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).context("解析 GitHub API 响应失败")
}

fn extract_error_message(resp: ureq::Response) -> String {
    let mut bytes = Vec::new();
    if resp
        .into_reader()
        .take(MAX_ERROR_BODY_BYTES as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return String::new();
    }
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|val| val["message"].as_str().map(str::trim).map(str::to_owned))
        .unwrap_or_default()
}

fn github_get(
    agent: &ureq::Agent,
    st: &State,
    source: GitHubAuthSource,
    token: Option<&SecretToken>,
    segments: &[&str],
    query: &[(&str, &str)],
) -> std::result::Result<ApiResponse, ApiError> {
    let url = build_api_url(segments, query).map_err(|err| ApiError {
        status: None,
        rate_limited: false,
        rate_limit: None,
        message: err.to_string(),
    })?;
    let mut req = agent
        .get(url.as_str())
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", API_VERSION)
        .set("User-Agent", USER_AGENT);
    if let Some(tok) = token {
        req = req.set("Authorization", &format!("Bearer {}", tok.expose()));
    }

    match req.call() {
        Ok(resp) => {
            let rate_limit = parse_rate_limit(&resp);
            let has_next_page = has_next_link(&resp);
            let json = read_json_body(resp, MAX_API_RESPONSE_BYTES).map_err(|err| ApiError {
                status: None,
                rate_limited: false,
                rate_limit,
                message: err.to_string(),
            })?;
            Ok(ApiResponse {
                json,
                rate_limit,
                has_next_page,
            })
        }
        Err(ureq::Error::Status(status, resp)) => {
            let rate_limit = parse_rate_limit(&resp);
            let retry_after = resp
                .header("Retry-After")
                .and_then(|v| v.trim().parse::<u64>().ok());
            let gh_msg = extract_error_message(resp);
            let gh_msg_lower = gh_msg.to_ascii_lowercase();
            let rate_limited = status == 429
                || (status == 403
                    && (rate_limit.is_some_and(|rl| rl.remaining == 0)
                        || retry_after.is_some()
                        || gh_msg_lower.contains("rate limit")));
            if status == 401 && source == GitHubAuthSource::GhCli {
                st.github.invalidate_gh_probe();
            }
            let message = if rate_limited {
                format_rate_limit_error(source, rate_limit, retry_after)
            } else {
                match status {
                    401 => match source {
                        GitHubAuthSource::Pat => {
                            "GitHub PAT 无效或已过期，请在设置中重新配置".to_owned()
                        }
                        GitHubAuthSource::GhCli => {
                            "本机 gh CLI 登录凭证已失效，请重新执行 gh auth login".to_owned()
                        }
                        GitHubAuthSource::Anonymous => {
                            "访问该资源需要 GitHub 认证，请配置 PAT 或登录 gh CLI".to_owned()
                        }
                    },
                    403 => {
                        if source == GitHubAuthSource::Anonymous {
                            "无权访问此 GitHub 资源，私有仓库请配置 PAT 或登录 gh CLI".to_owned()
                        } else if gh_msg.is_empty() {
                            "GitHub 拒绝访问（Token 权限不足）".to_owned()
                        } else {
                            format!("GitHub 拒绝访问（Token 权限不足）：{gh_msg}")
                        }
                    }
                    404 => {
                        if source == GitHubAuthSource::Anonymous {
                            "未找到指定的 GitHub 仓库或条目（若为私有仓库，请配置 PAT 或登录 gh CLI）"
                                .to_owned()
                        } else {
                            "未找到指定的 GitHub 仓库或条目".to_owned()
                        }
                    }
                    422 => {
                        if gh_msg.is_empty() {
                            "GitHub 请求参数无效".to_owned()
                        } else {
                            format!("GitHub 请求参数无效：{gh_msg}")
                        }
                    }
                    _ => {
                        if gh_msg.is_empty() {
                            format!("GitHub API 返回 HTTP {status}")
                        } else {
                            format!("GitHub API 返回 HTTP {status}：{gh_msg}")
                        }
                    }
                }
            };
            Err(ApiError {
                status: Some(status),
                rate_limited,
                rate_limit,
                message,
            })
        }
        Err(ureq::Error::Transport(transport)) => Err(ApiError {
            status: None,
            rate_limited: false,
            rate_limit: None,
            message: format!("连接 GitHub API 失败：{transport}"),
        }),
    }
}

fn pick_freshest_rate_limit(
    current: Option<GitHubRateLimit>,
    next: Option<GitHubRateLimit>,
) -> Option<GitHubRateLimit> {
    match (current, next) {
        (None, x) | (x, None) => x,
        (Some(a), Some(b)) => {
            if b.reset_at > a.reset_at {
                Some(b)
            } else if a.reset_at > b.reset_at {
                Some(a)
            } else if b.remaining <= a.remaining {
                Some(b)
            } else {
                Some(a)
            }
        }
    }
}

fn is_valid_github_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn parse_github_remote_url(raw_url: &str) -> Option<(String, String)> {
    let normalized = normalize_git_origin(raw_url)?;
    let rest = normalized.strip_prefix("github.com/")?;
    let mut parts = rest.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if parts.next().is_some()
        || !is_valid_github_segment(owner)
        || !is_valid_github_segment(repo)
    {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

fn discover_github_remotes(root: &Path) -> Result<Vec<GitHubRemoteRef>> {
    ensure!(root.is_dir(), "仓库路径不存在");
    let raw = match git(root, &["remote", "-v"]) {
        Ok(out) => out,
        Err(_) => return Ok(Vec::new()),
    };

    // Track `(is_fetch, url)` per remote name so `(fetch)` always takes precedence over `(push)`.
    let mut by_name: BTreeMap<String, (bool, String)> = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((name, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim();
        let rest = rest.trim();
        if name.is_empty() || rest.is_empty() {
            continue;
        }
        let (url_part, is_fetch) = if let Some(u) = rest.strip_suffix(" (fetch)") {
            (u.trim(), true)
        } else if let Some(u) = rest.strip_suffix(" (push)") {
            (u.trim(), false)
        } else {
            (rest, true)
        };
        match by_name.get(name) {
            Some((true, _)) => continue,
            Some((false, _)) if !is_fetch => continue,
            _ => {
                by_name.insert(name.to_owned(), (is_fetch, url_part.to_owned()));
            }
        }
    }

    let mut origin = None;
    let mut others = Vec::new();
    for (name, (_, raw_url)) in by_name {
        let Some((owner, repo)) = parse_github_remote_url(&raw_url) else {
            continue;
        };
        let item = GitHubRemoteRef {
            html_url: format!("https://github.com/{owner}/{repo}"),
            name,
            owner,
            repo,
        };
        if item.name == "origin" {
            origin = Some(item);
        } else {
            others.push(item);
        }
    }

    let mut remotes = Vec::with_capacity(others.len() + usize::from(origin.is_some()));
    if let Some(orig) = origin {
        remotes.push(orig);
    }
    remotes.extend(others);
    Ok(remotes)
}

fn select_remote<'a>(
    remotes: &'a [GitHubRemoteRef],
    requested: Option<&str>,
) -> Option<&'a GitHubRemoteRef> {
    if let Some(name) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        return remotes.iter().find(|r| r.name == name);
    }
    remotes
        .iter()
        .find(|r| r.name == "origin")
        .or_else(|| remotes.first())
}

fn require_remote<'a>(
    remotes: &'a [GitHubRemoteRef],
    requested: Option<&str>,
) -> Result<&'a GitHubRemoteRef> {
    if let Some(name) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        remotes
            .iter()
            .find(|r| r.name == name)
            .with_context(|| format!("未找到名为 {name} 的 GitHub 远端"))
    } else {
        select_remote(remotes, None).context("当前仓库未关联 GitHub (github.com) 远端")
    }
}

fn local_default_branch(root: &Path, remote_name: &str) -> Option<String> {
    let ref_name = format!("refs/remotes/{remote_name}/HEAD");
    if let Ok(short) = git(root, &["symbolic-ref", "--quiet", "--short", &ref_name]) {
        let prefix = format!("{remote_name}/");
        let branch = short.strip_prefix(&prefix).unwrap_or(&short).trim();
        if !branch.is_empty() {
            return Some(branch.to_owned());
        }
    }
    for candidate in ["main", "master"] {
        let remote_ref = format!("refs/remotes/{remote_name}/{candidate}");
        if git(root, &["show-ref", "--verify", "--quiet", &remote_ref]).is_ok() {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn cached_or_local_default_branch(
    st: &State,
    root: &Path,
    cred: &ResolvedCredential,
    remote: &GitHubRemoteRef,
) -> Option<String> {
    let cache_key = format!("default_branch:{}:{}:{}", cred.fingerprint, remote.owner, remote.repo);
    if let Some(cached) = st.github.get_default_branch(&cache_key)
        && cached.is_some()
    {
        return cached;
    }
    local_default_branch(root, &remote.name)
}

fn resolve_default_branch(
    agent: &ureq::Agent,
    st: &State,
    root: &Path,
    cred: &ResolvedCredential,
    remote: &GitHubRemoteRef,
    policy: CachePolicy,
) -> Option<String> {
    let cache_key = format!("default_branch:{}:{}:{}", cred.fingerprint, remote.owner, remote.repo);
    if policy == CachePolicy::UseCache
        && let Some(cached) = st.github.get_default_branch(&cache_key)
    {
        return cached.or_else(|| local_default_branch(root, &remote.name));
    }
    match github_get(
        agent,
        st,
        cred.source,
        cred.token.as_ref(),
        &["repos", &remote.owner, &remote.repo],
        &[],
    ) {
        Ok(resp) => {
            let branch = non_empty_str(&resp.json["default_branch"]);
            st.github.set_default_branch(cache_key, branch.clone());
            branch.or_else(|| local_default_branch(root, &remote.name))
        }
        Err(_) => local_default_branch(root, &remote.name),
    }
}

fn non_empty_str(val: &Value) -> Option<String> {
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_user(val: &Value) -> Result<GitHubUser> {
    let login = non_empty_str(&val["login"]).context("GitHub 用户响应缺少 login")?;
    Ok(GitHubUser {
        login,
        name: non_empty_str(&val["name"]),
        avatar_url: non_empty_str(&val["avatar_url"]),
        html_url: non_empty_str(&val["html_url"]),
    })
}

fn parse_actor(val: &Value) -> GitHubActor {
    let login = non_empty_str(&val["login"]).unwrap_or_else(|| "ghost".to_owned());
    GitHubActor {
        login,
        avatar_url: non_empty_str(&val["avatar_url"]),
        html_url: non_empty_str(&val["html_url"]),
    }
}

fn parse_actors(val: &Value) -> Vec<GitHubActor> {
    val.as_array()
        .map(|arr| arr.iter().map(parse_actor).collect())
        .unwrap_or_default()
}

fn parse_labels(val: &Value) -> Vec<GitHubLabel> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let name = non_empty_str(&item["name"])?;
                    Some(GitHubLabel {
                        name,
                        color: non_empty_str(&item["color"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_failed_check(item: &GitHubCheckItem) -> bool {
    item.status == "completed"
        && matches!(
            item.conclusion.as_deref(),
            Some("failure" | "timed_out" | "cancelled" | "action_required" | "startup_failure")
        )
}

fn excerpt_markdown(raw: &str, max_chars: usize) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for ch in trimmed.chars() {
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
    }
    let cleaned = out.trim_end();
    if truncated {
        Some(format!("{cleaned}..."))
    } else {
        Some(cleaned.to_owned())
    }
}

fn single_line_excerpt(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    excerpt_markdown(&collapsed, max_chars)
}

fn pull_status_label(pr: &GitHubPullSummary) -> &str {
    if pr.merged {
        "merged"
    } else if pr.draft {
        "draft"
    } else {
        &pr.state
    }
}

fn format_labels_inline(labels: &[GitHubLabel]) -> Option<String> {
    if labels.is_empty() {
        return None;
    }
    Some(
        labels
            .iter()
            .map(|l| l.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn format_pull_summary_quote(pr: &GitHubPullSummary) -> String {
    let mut lines = vec![
        format!("PR #{}: {}", pr.number, pr.title.trim()),
        format!("- 状态: {}", pull_status_label(pr)),
        format!("- 分支: `{}` -> `{}`", pr.head_ref, pr.base_ref),
        format!("- 作者: @{}", pr.author.login),
    ];
    if let Some(labels) = format_labels_inline(&pr.labels) {
        lines.push(format!("- 标签: {labels}"));
    }
    if !pr.html_url.is_empty() {
        lines.push(format!("- 链接: {}", pr.html_url));
    }
    lines.join("\n")
}

fn format_pull_detail_quote(
    pull: &GitHubPullDetail,
    checks: &GitHubChecksSummary,
    comments: &[GitHubPullComment],
) -> String {
    let pr = &pull.summary;
    let mut lines = vec![
        format!("PR #{}: {}", pr.number, pr.title.trim()),
        format!(
            "- 状态: {} | 变更: +{} / -{} ({} 个文件)",
            pull_status_label(pr),
            pull.additions,
            pull.deletions,
            pull.changed_files
        ),
        format!("- 分支: `{}` -> `{}`", pr.head_ref, pr.base_ref),
        format!("- 作者: @{}", pr.author.login),
    ];
    if let Some(labels) = format_labels_inline(&pr.labels) {
        lines.push(format!("- 标签: {labels}"));
    }
    if !pr.html_url.is_empty() {
        lines.push(format!("- 链接: {}", pr.html_url));
    }
    if checks.total > 0 {
        let overall = match checks.overall {
            GitHubChecksOverall::Success => "全部通过",
            GitHubChecksOverall::Failure => "存在失败",
            GitHubChecksOverall::Pending => "运行中",
            GitHubChecksOverall::Neutral => "中性/跳过",
            GitHubChecksOverall::None => "无",
        };
        lines.push(format!(
            "- CI 检查: {overall}（通过 {}/{}，失败 {}，进行中 {}）",
            checks.passed, checks.total, checks.failed, checks.pending
        ));
        for failed in checks.items.iter().filter(|item| is_failed_check(item)).take(5) {
            let conclusion = failed.conclusion.as_deref().unwrap_or("failure");
            match failed.html_url.as_deref() {
                Some(url) => lines.push(format!("  - 失败项: {} ({conclusion}) {url}", failed.name)),
                None => lines.push(format!("  - 失败项: {} ({conclusion})", failed.name)),
            }
        }
    }

    let mut out = lines.join("\n");
    if let Some(body_excerpt) = excerpt_markdown(&pull.body, 600) {
        out.push_str("\n\n### PR 说明\n");
        out.push_str(&body_excerpt);
    }

    let mut highlights: Vec<&GitHubPullComment> = comments
        .iter()
        .filter(|c| {
            c.state.as_deref() == Some("CHANGES_REQUESTED")
                || c.kind == GitHubPullCommentKind::ReviewComment
                || !c.body.trim().is_empty()
                || c.state.as_deref() == Some("APPROVED")
        })
        .collect();
    highlights.sort_by_key(|c| {
        let priority = match (c.kind, c.state.as_deref()) {
            (GitHubPullCommentKind::Review, Some("CHANGES_REQUESTED")) => 0u8,
            (GitHubPullCommentKind::ReviewComment, _) => 1,
            (GitHubPullCommentKind::Review, _) => 2,
            (GitHubPullCommentKind::Comment, _) => 3,
        };
        (priority, c.created_at.as_str(), c.id)
    });
    if !highlights.is_empty() {
        out.push_str("\n\n### 评审与讨论要点");
        for item in highlights.into_iter().take(5) {
            let loc = match (item.path.as_deref(), item.line) {
                (Some(path), Some(line)) => format!(" `{path}:{line}`"),
                (Some(path), None) => format!(" `{path}`"),
                _ => String::new(),
            };
            let state_tag = item
                .state
                .as_deref()
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            let text = single_line_excerpt(&item.body, 200).unwrap_or_default();
            if text.is_empty() {
                out.push_str(&format!("\n- [@{}]{state_tag}{loc}", item.author.login));
            } else {
                out.push_str(&format!(
                    "\n- [@{}]{state_tag}{loc}: {text}",
                    item.author.login
                ));
            }
        }
    }
    out
}

fn format_issue_summary_quote(issue: &GitHubIssueSummary) -> String {
    let mut lines = vec![
        format!("Issue #{}: {}", issue.number, issue.title.trim()),
        format!("- 状态: {}", issue.state),
        format!("- 作者: @{}", issue.author.login),
    ];
    if let Some(labels) = format_labels_inline(&issue.labels) {
        lines.push(format!("- 标签: {labels}"));
    }
    if !issue.html_url.is_empty() {
        lines.push(format!("- 链接: {}", issue.html_url));
    }
    lines.join("\n")
}

fn format_issue_detail_quote(
    issue: &GitHubIssueDetail,
    comments: &[GitHubIssueComment],
) -> String {
    let summary = &issue.summary;
    let state_line = match issue.state_reason.as_deref() {
        Some(reason) => format!("- 状态: {} ({reason})", summary.state),
        None => format!("- 状态: {}", summary.state),
    };
    let mut lines = vec![
        format!("Issue #{}: {}", summary.number, summary.title.trim()),
        state_line,
        format!("- 作者: @{}", summary.author.login),
    ];
    if let Some(labels) = format_labels_inline(&summary.labels) {
        lines.push(format!("- 标签: {labels}"));
    }
    if !summary.assignees.is_empty() {
        let assignees = summary
            .assignees
            .iter()
            .map(|a| format!("@{}", a.login))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("- 负责人: {assignees}"));
    }
    if !summary.html_url.is_empty() {
        lines.push(format!("- 链接: {}", summary.html_url));
    }
    let mut out = lines.join("\n");
    if let Some(body_excerpt) = excerpt_markdown(&issue.body, 800) {
        out.push_str("\n\n### Issue 描述\n");
        out.push_str(&body_excerpt);
    }
    let non_empty_comments: Vec<&GitHubIssueComment> = comments
        .iter()
        .filter(|c| !c.body.trim().is_empty())
        .collect();
    if !non_empty_comments.is_empty() {
        out.push_str("\n\n### 讨论摘录");
        let start = non_empty_comments.len().saturating_sub(3);
        for item in &non_empty_comments[start..] {
            if let Some(text) = single_line_excerpt(&item.body, 200) {
                out.push_str(&format!("\n- [@{}]: {text}", item.author.login));
            }
        }
    }
    out
}

fn parse_pull_summary(item: &Value) -> Option<GitHubPullSummary> {
    let number = item["number"].as_u64()?;
    let merged = item["merged"].as_bool().unwrap_or(false)
        || non_empty_str(&item["merged_at"]).is_some();
    let mut summary = GitHubPullSummary {
        number,
        title: item["title"].as_str().unwrap_or("").to_owned(),
        state: item["state"].as_str().unwrap_or("open").to_owned(),
        draft: item["draft"].as_bool().unwrap_or(false),
        merged,
        author: parse_actor(&item["user"]),
        head_ref: item["head"]["ref"].as_str().unwrap_or("").to_owned(),
        base_ref: item["base"]["ref"].as_str().unwrap_or("").to_owned(),
        head_sha: item["head"]["sha"].as_str().unwrap_or("").to_owned(),
        comments_count: item["comments"].as_u64().unwrap_or(0),
        created_at: item["created_at"].as_str().unwrap_or("").to_owned(),
        updated_at: item["updated_at"].as_str().unwrap_or("").to_owned(),
        html_url: item["html_url"].as_str().unwrap_or("").to_owned(),
        labels: parse_labels(&item["labels"]),
        quote_text: String::new(),
    };
    summary.quote_text = format_pull_summary_quote(&summary);
    Some(summary)
}

fn parse_pull_detail(item: &Value) -> Result<GitHubPullDetail> {
    let summary = parse_pull_summary(item).context("GitHub PR 详情格式无效")?;
    Ok(GitHubPullDetail {
        summary,
        body: item["body"].as_str().unwrap_or("").to_owned(),
        merged_at: non_empty_str(&item["merged_at"]),
        review_comments_count: item["review_comments"].as_u64().unwrap_or(0),
        commits_count: item["commits"].as_u64().unwrap_or(0),
        additions: item["additions"].as_u64().unwrap_or(0),
        deletions: item["deletions"].as_u64().unwrap_or(0),
        changed_files: item["changed_files"].as_u64().unwrap_or(0),
        mergeable: item["mergeable"].as_bool(),
        mergeable_state: non_empty_str(&item["mergeable_state"]),
    })
}

fn parse_issue_summary(item: &Value) -> Option<GitHubIssueSummary> {
    let number = item["number"].as_u64()?;
    let mut summary = GitHubIssueSummary {
        number,
        title: item["title"].as_str().unwrap_or("").to_owned(),
        state: item["state"].as_str().unwrap_or("open").to_owned(),
        author: parse_actor(&item["user"]),
        comments_count: item["comments"].as_u64().unwrap_or(0),
        created_at: item["created_at"].as_str().unwrap_or("").to_owned(),
        updated_at: item["updated_at"].as_str().unwrap_or("").to_owned(),
        html_url: item["html_url"].as_str().unwrap_or("").to_owned(),
        labels: parse_labels(&item["labels"]),
        assignees: parse_actors(&item["assignees"]),
        quote_text: String::new(),
    };
    summary.quote_text = format_issue_summary_quote(&summary);
    Some(summary)
}

fn parse_issue_detail(item: &Value) -> Result<GitHubIssueDetail> {
    let summary = parse_issue_summary(item).context("GitHub Issue 详情格式无效")?;
    Ok(GitHubIssueDetail {
        summary,
        body: item["body"].as_str().unwrap_or("").to_owned(),
        state_reason: non_empty_str(&item["state_reason"]),
        closed_at: non_empty_str(&item["closed_at"]),
    })
}

fn parse_issue_comments(val: &Value) -> Vec<GitHubIssueComment> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item["id"].as_u64()?;
                    Some(GitHubIssueComment {
                        id,
                        author: parse_actor(&item["user"]),
                        body: item["body"].as_str().unwrap_or("").to_owned(),
                        created_at: item["created_at"].as_str().unwrap_or("").to_owned(),
                        updated_at: non_empty_str(&item["updated_at"]),
                        html_url: non_empty_str(&item["html_url"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_pull_files(val: &Value) -> Vec<GitHubPullFile> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let filename = non_empty_str(&item["filename"])?;
                    Some(GitHubPullFile {
                        filename,
                        previous_filename: non_empty_str(&item["previous_filename"]),
                        status: item["status"].as_str().unwrap_or("modified").to_owned(),
                        additions: item["additions"].as_u64().unwrap_or(0),
                        deletions: item["deletions"].as_u64().unwrap_or(0),
                        changes: item["changes"].as_u64().unwrap_or(0),
                        patch: item["patch"].as_str().map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_check_runs(val: &Value) -> Vec<GitHubCheckItem> {
    val["check_runs"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|run| {
                    let name = non_empty_str(&run["name"])?;
                    let status = run["status"].as_str().unwrap_or("queued").to_owned();
                    let conclusion = non_empty_str(&run["conclusion"]);
                    let html_url = non_empty_str(&run["html_url"])
                        .or_else(|| non_empty_str(&run["details_url"]));
                    let app_name = non_empty_str(&run["app"]["name"]);
                    Some(GitHubCheckItem {
                        name,
                        status,
                        conclusion,
                        html_url,
                        app_name,
                        started_at: non_empty_str(&run["started_at"]),
                        completed_at: non_empty_str(&run["completed_at"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_commit_statuses(val: &Value) -> Vec<GitHubCheckItem> {
    val["statuses"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|st_item| {
                    let name = non_empty_str(&st_item["context"])?;
                    let raw_state = st_item["state"].as_str().unwrap_or("pending");
                    let (status, conclusion) = match raw_state {
                        "success" => ("completed".to_owned(), Some("success".to_owned())),
                        "failure" | "error" => ("completed".to_owned(), Some("failure".to_owned())),
                        _ => ("in_progress".to_owned(), None),
                    };
                    let completed_at = if status == "completed" {
                        non_empty_str(&st_item["updated_at"])
                    } else {
                        None
                    };
                    Some(GitHubCheckItem {
                        name,
                        status,
                        conclusion,
                        html_url: non_empty_str(&st_item["target_url"]),
                        app_name: None,
                        started_at: non_empty_str(&st_item["created_at"]),
                        completed_at,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn fetch_commit_checks(
    agent: &ureq::Agent,
    st: &State,
    cred: &ResolvedCredential,
    owner: &str,
    repo: &str,
    git_ref: &str,
) -> std::result::Result<(GitHubChecksSummary, Option<GitHubRateLimit>, bool), ApiError> {
    let (runs_res, status_res) = std::thread::scope(|scope| {
        let runs_handle = scope.spawn(|| {
            github_get(
                agent,
                st,
                cred.source,
                cred.token.as_ref(),
                &["repos", owner, repo, "commits", git_ref, "check-runs"],
                &[("per_page", "100")],
            )
        });
        let status_handle = scope.spawn(|| {
            github_get(
                agent,
                st,
                cred.source,
                cred.token.as_ref(),
                &["repos", owner, repo, "commits", git_ref, "status"],
                &[],
            )
        });
        (
            runs_handle.join().expect("github check-runs thread panicked"),
            status_handle.join().expect("github commit-status thread panicked"),
        )
    });

    let mut rate_limit = None;
    let mut items = Vec::new();
    let mut ref_missing = false;

    match runs_res {
        Ok(resp) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, resp.rate_limit);
            items.extend(parse_check_runs(&resp.json));
        }
        Err(err) if err.rate_limited => return Err(err),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
            if matches!(err.status, Some(404 | 422)) {
                ref_missing = true;
            }
        }
    }

    match status_res {
        Ok(resp) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, resp.rate_limit);
            let legacy = parse_commit_statuses(&resp.json);
            for item in legacy {
                let duplicate = items
                    .iter()
                    .any(|existing| existing.name == item.name && existing.html_url == item.html_url);
                if !duplicate {
                    items.push(item);
                }
            }
            ref_missing = false;
        }
        Err(err) if err.rate_limited => return Err(err),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
            if matches!(err.status, Some(404 | 422)) && items.is_empty() {
                ref_missing = true;
            }
        }
    }

    Ok((GitHubChecksSummary::from_items(items), rate_limit, ref_missing))
}

fn encode_branch_path(branch: &str) -> String {
    branch
        .split('/')
        .map(|segment| {
            let mut out = String::with_capacity(segment.len());
            for byte in segment.as_bytes() {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                    out.push(char::from(*byte));
                } else {
                    use std::fmt::Write;
                    let _ = write!(&mut out, "%{byte:02X}");
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn build_new_pr_url(
    owner: &str,
    repo: &str,
    default_branch: Option<&str>,
    branch: Option<&str>,
) -> String {
    let Some(branch) = branch.map(str::trim).filter(|b| !b.is_empty()) else {
        return String::new();
    };
    let encoded_branch = encode_branch_path(branch);
    match default_branch.map(str::trim).filter(|b| !b.is_empty()) {
        Some(base) if base == branch => String::new(),
        Some(base) => {
            let encoded_base = encode_branch_path(base);
            format!(
                "https://github.com/{owner}/{repo}/compare/{encoded_base}...{encoded_branch}?expand=1"
            )
        }
        None => format!("https://github.com/{owner}/{repo}/compare/{encoded_branch}?expand=1"),
    }
}

fn parse_optional_string(body: &Value, key: &str) -> Result<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => bail!("字段 {key} 无效"),
    }
}

fn parse_optional_bool(body: &Value, key: &str) -> Result<bool> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v
            .as_bool()
            .with_context(|| format!("字段 {key} 必须为布尔值")),
    }
}

fn parse_state_filter(body: &Value) -> Result<&'static str> {
    match body.get("state") {
        None | Some(Value::Null) => Ok("open"),
        Some(Value::String(raw)) => match raw.trim() {
            "" | "open" => Ok("open"),
            "closed" => Ok("closed"),
            "all" => Ok("all"),
            other => bail!("字段 state 无效: {other}"),
        },
        Some(_) => bail!("字段 state 无效"),
    }
}

fn parse_page(body: &Value) -> Result<u64> {
    match body.get("page") {
        None | Some(Value::Null) => Ok(1),
        Some(v) => {
            let page = v.as_u64().context("字段 page 必须为正整数")?;
            ensure!(page >= 1, "字段 page 必须大于等于 1");
            Ok(page)
        }
    }
}

fn parse_per_page(body: &Value) -> Result<u64> {
    match body.get("perPage") {
        None | Some(Value::Null) => Ok(DEFAULT_PER_PAGE),
        Some(v) => {
            let per_page = v.as_u64().context("字段 perPage 必须为正整数")?;
            ensure!(per_page >= 1, "字段 perPage 必须大于等于 1");
            Ok(per_page.min(MAX_PER_PAGE))
        }
    }
}

fn parse_item_number(body: &Value) -> Result<u64> {
    let number = body
        .get("number")
        .and_then(Value::as_u64)
        .context("缺少字段 number")?;
    ensure!(number >= 1, "字段 number 无效");
    Ok(number)
}

fn required_root(body: &Value) -> Result<&Path> {
    let root = field(body, "root")?.trim();
    ensure!(!root.is_empty(), "缺少字段 root");
    Ok(Path::new(root))
}

fn parse_anonymous_rate_limit(agent: &ureq::Agent, st: &State) -> Option<GitHubRateLimit> {
    let resp = github_get(
        agent,
        st,
        GitHubAuthSource::Anonymous,
        None,
        &["rate_limit"],
        &[],
    )
    .ok()?;
    if let Some(rl) = resp.rate_limit {
        return Some(rl);
    }
    let core = &resp.json["resources"]["core"];
    let limit = core["limit"].as_u64()?;
    let remaining = core["remaining"].as_u64()?;
    let reset_at = core["reset"].as_i64()?.checked_mul(1000)?;
    Some(GitHubRateLimit {
        limit,
        remaining,
        reset_at,
    })
}

fn auth_status_internal(st: &State, policy: CachePolicy) -> Result<GitHubAuthStatus> {
    let stored_pat = st.read_snapshot(read_stored_pat_in)?;
    let has_pat = stored_pat.is_some();
    let gh = probe_gh_cli(st, policy);

    let (source, token) = if let Some(pat) = stored_pat {
        (GitHubAuthSource::Pat, Some(pat))
    } else if gh.logged_in && gh.token.is_some() {
        (GitHubAuthSource::GhCli, gh.token)
    } else {
        (GitHubAuthSource::Anonymous, None)
    };

    let cache_key = format!(
        "{}:{}:{}:{}",
        credential_fingerprint(source, token.as_ref()),
        has_pat,
        gh.available,
        gh.logged_in
    );
    if policy == CachePolicy::UseCache
        && let Some(cached) = st.github.get_auth_status(&cache_key)
    {
        return Ok(cached);
    }

    let agent = build_http_agent();
    let (status, should_cache) = match token.as_ref() {
        Some(tok) => match github_get(&agent, st, source, Some(tok), &["user"], &[]) {
            Ok(resp) => match parse_user(&resp.json) {
                Ok(user) => (
                    GitHubAuthStatus {
                        source,
                        has_pat,
                        gh_available: gh.available,
                        gh_logged_in: gh.logged_in,
                        authenticated: true,
                        user: Some(user),
                        rate_limit: resp.rate_limit,
                        error: None,
                    },
                    true,
                ),
                Err(err) => (
                    GitHubAuthStatus {
                        source,
                        has_pat,
                        gh_available: gh.available,
                        gh_logged_in: gh.logged_in,
                        authenticated: false,
                        user: None,
                        rate_limit: resp.rate_limit,
                        error: Some(err.to_string()),
                    },
                    false,
                ),
            },
            Err(err) => {
                let cacheable = matches!(err.status, Some(401 | 403));
                (
                    GitHubAuthStatus {
                        source,
                        has_pat,
                        gh_available: gh.available,
                        gh_logged_in: gh.logged_in,
                        authenticated: false,
                        user: None,
                        rate_limit: err.rate_limit,
                        error: Some(err.message),
                    },
                    cacheable,
                )
            }
        },
        None => {
            let rate_limit = parse_anonymous_rate_limit(&agent, st);
            (
                GitHubAuthStatus {
                    source: GitHubAuthSource::Anonymous,
                    has_pat: false,
                    gh_available: gh.available,
                    gh_logged_in: false,
                    authenticated: false,
                    user: None,
                    rate_limit,
                    error: None,
                },
                rate_limit.is_some(),
            )
        }
    };

    if should_cache {
        st.github.set_auth_status(cache_key, status.clone());
    }
    Ok(status)
}

fn handle_auth_status(st: &State, body: &Value) -> Result<Value> {
    let policy = CachePolicy::from_force_refresh(parse_optional_bool(body, "forceRefresh")?);
    let status = auth_status_internal(st, policy)?;
    Ok(serde_json::to_value(status)?)
}

fn handle_auth_config(st: &State, body: &Value) -> Result<Value> {
    let next_pat = match body.get("pat") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                ensure!(
                    trimmed.len() <= MAX_TOKEN_LEN
                        && !trimmed
                            .chars()
                            .any(|ch| ch.is_control() || ch.is_whitespace()),
                    "Personal Access Token 格式无效"
                );
                Some(SecretToken(trimmed.to_owned()))
            }
        }
        Some(_) => bail!("字段 pat 无效"),
    };

    if let Some(pat) = next_pat {
        let agent = build_http_agent();
        let resp = github_get(&agent, st, GitHubAuthSource::Pat, Some(&pat), &["user"], &[])
            .map_err(ApiError::into_anyhow)?;
        let user = parse_user(&resp.json)?;
        save_stored_pat(st, pat.expose())?;
        st.github.invalidate_all();

        let gh = probe_gh_cli(st, CachePolicy::ForceRefresh);
        let status = GitHubAuthStatus {
            source: GitHubAuthSource::Pat,
            has_pat: true,
            gh_available: gh.available,
            gh_logged_in: gh.logged_in,
            authenticated: true,
            user: Some(user),
            rate_limit: resp.rate_limit,
            error: None,
        };
        let cache_key = format!(
            "{}:{}:{}:{}",
            credential_fingerprint(GitHubAuthSource::Pat, Some(&pat)),
            true,
            gh.available,
            gh.logged_in
        );
        st.github.set_auth_status(cache_key, status.clone());
        return Ok(serde_json::to_value(status)?);
    }

    save_stored_pat(st, "")?;
    st.github.invalidate_all();
    let status = auth_status_internal(st, CachePolicy::ForceRefresh)?;
    Ok(serde_json::to_value(status)?)
}

fn handle_repo(st: &State, body: &Value) -> Result<Value> {
    let root = required_root(body)?;
    let requested_remote = parse_optional_string(body, "remote")?;
    let policy = CachePolicy::from_force_refresh(parse_optional_bool(body, "forceRefresh")?);

    let cred = resolve_credential(st, policy)?;
    let remotes = discover_github_remotes(root)?;
    let Some(selected) = select_remote(&remotes, requested_remote.as_deref()).cloned() else {
        return Ok(serde_json::to_value(GitHubRepoResponse {
            connected: false,
            remote_name: None,
            owner: None,
            repo: None,
            html_url: None,
            remotes,
            default_branch: None,
            auth_source: cred.source,
        })?);
    };

    let agent = build_http_agent();
    let default_branch = resolve_default_branch(&agent, st, root, &cred, &selected, policy);
    Ok(serde_json::to_value(GitHubRepoResponse {
        connected: true,
        remote_name: Some(selected.name),
        owner: Some(selected.owner),
        repo: Some(selected.repo),
        html_url: Some(selected.html_url),
        remotes,
        default_branch,
        auth_source: cred.source,
    })?)
}

fn handle_pulls(st: &State, body: &Value) -> Result<Value> {
    let root = required_root(body)?;
    let requested_remote = parse_optional_string(body, "remote")?;
    let state = parse_state_filter(body)?;
    let page = parse_page(body)?;
    let per_page = parse_per_page(body)?;
    let policy = CachePolicy::from_force_refresh(parse_optional_bool(body, "forceRefresh")?);

    let remotes = discover_github_remotes(root)?;
    let selected = require_remote(&remotes, requested_remote.as_deref())?;
    let cred = resolve_credential(st, policy)?;

    let cache_key = format!(
        "pulls:{}:{}:{}:{}:{}:{}:{}",
        cred.fingerprint, selected.name, selected.owner, selected.repo, state, page, per_page
    );
    if policy == CachePolicy::UseCache
        && let Some(cached) = st.github.get_response(&cache_key)
    {
        return Ok(cached);
    }

    let agent = build_http_agent();
    let page_str = page.to_string();
    let per_page_str = per_page.to_string();
    let resp = github_get(
        &agent,
        st,
        cred.source,
        cred.token.as_ref(),
        &["repos", &selected.owner, &selected.repo, "pulls"],
        &[
            ("state", state),
            ("sort", "updated"),
            ("direction", "desc"),
            ("page", &page_str),
            ("per_page", &per_page_str),
        ],
    )
    .map_err(ApiError::into_anyhow)?;

    let arr = resp
        .json
        .as_array()
        .context("GitHub Pull Requests 响应格式无效")?;
    let default_branch = arr
        .first()
        .and_then(|item| non_empty_str(&item["base"]["repo"]["default_branch"]))
        .or_else(|| cached_or_local_default_branch(st, root, &cred, selected));
    if let Some(branch) = default_branch.clone() {
        let meta_key = format!(
            "default_branch:{}:{}:{}",
            cred.fingerprint, selected.owner, selected.repo
        );
        st.github.set_default_branch(meta_key, Some(branch));
    }

    let items: Vec<GitHubPullSummary> = arr.iter().filter_map(parse_pull_summary).collect();
    let out = serde_json::to_value(GitHubPullsResponse {
        repo: GitHubRepoSummary {
            remote_name: selected.name.clone(),
            owner: selected.owner.clone(),
            repo: selected.repo.clone(),
            html_url: selected.html_url.clone(),
            default_branch,
        },
        items,
        has_more: resp.has_next_page,
        rate_limit: resp.rate_limit,
    })?;
    st.github.set_response(cache_key, out.clone(), LIST_CACHE_TTL);
    Ok(out)
}

fn handle_pull_detail(st: &State, body: &Value) -> Result<Value> {
    let root = required_root(body)?;
    let requested_remote = parse_optional_string(body, "remote")?;
    let number = parse_item_number(body)?;
    let policy = CachePolicy::from_force_refresh(parse_optional_bool(body, "forceRefresh")?);

    let remotes = discover_github_remotes(root)?;
    let selected = require_remote(&remotes, requested_remote.as_deref())?;
    let cred = resolve_credential(st, policy)?;

    let cache_key = format!(
        "pull_detail:{}:{}:{}:{}",
        cred.fingerprint, selected.owner, selected.repo, number
    );
    if policy == CachePolicy::UseCache
        && let Some(cached) = st.github.get_response(&cache_key)
    {
        return Ok(cached);
    }

    let agent = build_http_agent();
    let num_str = number.to_string();
    let pr_resp = github_get(
        &agent,
        st,
        cred.source,
        cred.token.as_ref(),
        &["repos", &selected.owner, &selected.repo, "pulls", &num_str],
        &[],
    )
    .map_err(ApiError::into_anyhow)?;
    let pull = parse_pull_detail(&pr_resp.json)?;
    let mut rate_limit = pr_resp.rate_limit;
    let head_sha = pull.summary.head_sha.clone();

    let (checks_res, issue_comments_res, reviews_res, review_comments_res, files_res) =
        std::thread::scope(|scope| {
            let checks_h = scope.spawn(|| {
                if head_sha.is_empty() {
                    Ok((GitHubChecksSummary::empty(), None, false))
                } else {
                    fetch_commit_checks(&agent, st, &cred, &selected.owner, &selected.repo, &head_sha)
                }
            });
            let issue_comments_h = scope.spawn(|| {
                github_get(
                    &agent,
                    st,
                    cred.source,
                    cred.token.as_ref(),
                    &[
                        "repos",
                        &selected.owner,
                        &selected.repo,
                        "issues",
                        &num_str,
                        "comments",
                    ],
                    &[("per_page", "100")],
                )
            });
            let reviews_h = scope.spawn(|| {
                github_get(
                    &agent,
                    st,
                    cred.source,
                    cred.token.as_ref(),
                    &[
                        "repos",
                        &selected.owner,
                        &selected.repo,
                        "pulls",
                        &num_str,
                        "reviews",
                    ],
                    &[("per_page", "100")],
                )
            });
            let review_comments_h = scope.spawn(|| {
                github_get(
                    &agent,
                    st,
                    cred.source,
                    cred.token.as_ref(),
                    &[
                        "repos",
                        &selected.owner,
                        &selected.repo,
                        "pulls",
                        &num_str,
                        "comments",
                    ],
                    &[("per_page", "100")],
                )
            });
            let files_h = scope.spawn(|| {
                github_get(
                    &agent,
                    st,
                    cred.source,
                    cred.token.as_ref(),
                    &[
                        "repos",
                        &selected.owner,
                        &selected.repo,
                        "pulls",
                        &num_str,
                        "files",
                    ],
                    &[("per_page", "100")],
                )
            });
            (
                checks_h.join().expect("github pr checks thread panicked"),
                issue_comments_h
                    .join()
                    .expect("github pr issue comments thread panicked"),
                reviews_h.join().expect("github pr reviews thread panicked"),
                review_comments_h
                    .join()
                    .expect("github pr review comments thread panicked"),
                files_h.join().expect("github pr files thread panicked"),
            )
        });

    let checks = match checks_res {
        Ok((summary, rl, _)) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, rl);
            summary
        }
        Err(err) if err.rate_limited => return Err(err.into_anyhow()),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
            GitHubChecksSummary::empty()
        }
    };

    let mut comments = Vec::new();
    match issue_comments_res {
        Ok(resp) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, resp.rate_limit);
            for item in parse_issue_comments(&resp.json) {
                comments.push(GitHubPullComment {
                    id: item.id,
                    kind: GitHubPullCommentKind::Comment,
                    author: item.author,
                    body: item.body,
                    state: None,
                    path: None,
                    line: None,
                    created_at: item.created_at,
                    updated_at: item.updated_at,
                    html_url: item.html_url,
                });
            }
        }
        Err(err) if err.rate_limited => return Err(err.into_anyhow()),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
        }
    }

    match reviews_res {
        Ok(resp) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, resp.rate_limit);
            if let Some(arr) = resp.json.as_array() {
                for item in arr {
                    let Some(id) = item["id"].as_u64() else {
                        continue;
                    };
                    let state = non_empty_str(&item["state"]);
                    let body = item["body"].as_str().unwrap_or("").to_owned();
                    if state.as_deref() == Some("PENDING") {
                        continue;
                    }
                    if state.as_deref() == Some("COMMENTED") && body.trim().is_empty() {
                        continue;
                    }
                    let created_at = non_empty_str(&item["submitted_at"]).unwrap_or_default();
                    comments.push(GitHubPullComment {
                        id,
                        kind: GitHubPullCommentKind::Review,
                        author: parse_actor(&item["user"]),
                        body,
                        state,
                        path: None,
                        line: None,
                        created_at,
                        updated_at: None,
                        html_url: non_empty_str(&item["html_url"]),
                    });
                }
            }
        }
        Err(err) if err.rate_limited => return Err(err.into_anyhow()),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
        }
    }

    match review_comments_res {
        Ok(resp) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, resp.rate_limit);
            if let Some(arr) = resp.json.as_array() {
                for item in arr {
                    let Some(id) = item["id"].as_u64() else {
                        continue;
                    };
                    let line = item["line"]
                        .as_u64()
                        .or_else(|| item["original_line"].as_u64());
                    comments.push(GitHubPullComment {
                        id,
                        kind: GitHubPullCommentKind::ReviewComment,
                        author: parse_actor(&item["user"]),
                        body: item["body"].as_str().unwrap_or("").to_owned(),
                        state: None,
                        path: non_empty_str(&item["path"]),
                        line,
                        created_at: item["created_at"].as_str().unwrap_or("").to_owned(),
                        updated_at: non_empty_str(&item["updated_at"]),
                        html_url: non_empty_str(&item["html_url"]),
                    });
                }
            }
        }
        Err(err) if err.rate_limited => return Err(err.into_anyhow()),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
        }
    }

    comments.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));

    let files = match files_res {
        Ok(resp) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, resp.rate_limit);
            parse_pull_files(&resp.json)
        }
        Err(err) if err.rate_limited => return Err(err.into_anyhow()),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
            Vec::new()
        }
    };

    let quote_text = format_pull_detail_quote(&pull, &checks, &comments);
    let out = serde_json::to_value(GitHubPullDetailResponse {
        pull,
        checks,
        comments,
        files,
        quote_text,
        rate_limit,
    })?;
    st.github
        .set_response(cache_key, out.clone(), DETAIL_CACHE_TTL);
    Ok(out)
}

fn handle_issues(st: &State, body: &Value) -> Result<Value> {
    let root = required_root(body)?;
    let requested_remote = parse_optional_string(body, "remote")?;
    let state = parse_state_filter(body)?;
    let page = parse_page(body)?;
    let per_page = parse_per_page(body)?;
    let policy = CachePolicy::from_force_refresh(parse_optional_bool(body, "forceRefresh")?);

    let remotes = discover_github_remotes(root)?;
    let selected = require_remote(&remotes, requested_remote.as_deref())?;
    let cred = resolve_credential(st, policy)?;

    let cache_key = format!(
        "issues:{}:{}:{}:{}:{}:{}:{}",
        cred.fingerprint, selected.name, selected.owner, selected.repo, state, page, per_page
    );
    if policy == CachePolicy::UseCache
        && let Some(cached) = st.github.get_response(&cache_key)
    {
        return Ok(cached);
    }

    let agent = build_http_agent();
    let page_str = page.to_string();
    let per_page_str = per_page.to_string();
    let resp = github_get(
        &agent,
        st,
        cred.source,
        cred.token.as_ref(),
        &["repos", &selected.owner, &selected.repo, "issues"],
        &[
            ("state", state),
            ("sort", "updated"),
            ("direction", "desc"),
            ("page", &page_str),
            ("per_page", &per_page_str),
        ],
    )
    .map_err(ApiError::into_anyhow)?;

    let arr = resp.json.as_array().context("GitHub Issues 响应格式无效")?;
    let items: Vec<GitHubIssueSummary> = arr
        .iter()
        .filter(|item| !item.get("pull_request").is_some_and(|v| !v.is_null()))
        .filter_map(parse_issue_summary)
        .collect();
    let default_branch = cached_or_local_default_branch(st, root, &cred, selected);

    let out = serde_json::to_value(GitHubIssuesResponse {
        repo: GitHubRepoSummary {
            remote_name: selected.name.clone(),
            owner: selected.owner.clone(),
            repo: selected.repo.clone(),
            html_url: selected.html_url.clone(),
            default_branch,
        },
        items,
        has_more: resp.has_next_page,
        rate_limit: resp.rate_limit,
    })?;
    st.github.set_response(cache_key, out.clone(), LIST_CACHE_TTL);
    Ok(out)
}

fn handle_issue_detail(st: &State, body: &Value) -> Result<Value> {
    let root = required_root(body)?;
    let requested_remote = parse_optional_string(body, "remote")?;
    let number = parse_item_number(body)?;
    let policy = CachePolicy::from_force_refresh(parse_optional_bool(body, "forceRefresh")?);

    let remotes = discover_github_remotes(root)?;
    let selected = require_remote(&remotes, requested_remote.as_deref())?;
    let cred = resolve_credential(st, policy)?;

    let cache_key = format!(
        "issue_detail:{}:{}:{}:{}",
        cred.fingerprint, selected.owner, selected.repo, number
    );
    if policy == CachePolicy::UseCache
        && let Some(cached) = st.github.get_response(&cache_key)
    {
        return Ok(cached);
    }

    let agent = build_http_agent();
    let num_str = number.to_string();
    let (issue_res, comments_res) = std::thread::scope(|scope| {
        let issue_h = scope.spawn(|| {
            github_get(
                &agent,
                st,
                cred.source,
                cred.token.as_ref(),
                &["repos", &selected.owner, &selected.repo, "issues", &num_str],
                &[],
            )
        });
        let comments_h = scope.spawn(|| {
            github_get(
                &agent,
                st,
                cred.source,
                cred.token.as_ref(),
                &[
                    "repos",
                    &selected.owner,
                    &selected.repo,
                    "issues",
                    &num_str,
                    "comments",
                ],
                &[("per_page", "100")],
            )
        });
        (
            issue_h.join().expect("github issue detail thread panicked"),
            comments_h
                .join()
                .expect("github issue comments thread panicked"),
        )
    });

    let issue_resp = issue_res.map_err(ApiError::into_anyhow)?;
    let issue = parse_issue_detail(&issue_resp.json)?;
    let mut rate_limit = issue_resp.rate_limit;
    let comments = match comments_res {
        Ok(resp) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, resp.rate_limit);
            parse_issue_comments(&resp.json)
        }
        Err(err) if err.rate_limited => return Err(err.into_anyhow()),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
            Vec::new()
        }
    };

    let quote_text = format_issue_detail_quote(&issue, &comments);
    let out = serde_json::to_value(GitHubIssueDetailResponse {
        issue,
        comments,
        quote_text,
        rate_limit,
    })?;
    st.github
        .set_response(cache_key, out.clone(), DETAIL_CACHE_TTL);
    Ok(out)
}

fn find_open_pull_for_branch(
    agent: &ureq::Agent,
    st: &State,
    cred: &ResolvedCredential,
    selected: &GitHubRemoteRef,
    remotes: &[GitHubRemoteRef],
    branch: &str,
) -> std::result::Result<(Option<GitHubPullSummary>, Option<GitHubRateLimit>), ApiError> {
    let mut head_owners = vec![selected.owner.as_str()];
    for remote in remotes {
        if !head_owners.contains(&remote.owner.as_str()) {
            head_owners.push(remote.owner.as_str());
        }
    }

    let mut rate_limit = None;
    for head_owner in head_owners {
        let head_filter = format!("{head_owner}:{branch}");
        let resp = github_get(
            agent,
            st,
            cred.source,
            cred.token.as_ref(),
            &["repos", &selected.owner, &selected.repo, "pulls"],
            &[
                ("state", "open"),
                ("head", &head_filter),
                ("per_page", "10"),
            ],
        )?;
        rate_limit = pick_freshest_rate_limit(rate_limit, resp.rate_limit);
        if let Some(arr) = resp.json.as_array() {
            let matched = arr
                .iter()
                .filter_map(parse_pull_summary)
                .find(|pr| pr.head_ref == branch)
                .or_else(|| arr.iter().filter_map(parse_pull_summary).next());
            if matched.is_some() {
                return Ok((matched, rate_limit));
            }
        }
    }
    Ok((None, rate_limit))
}

fn handle_branch_status(st: &State, body: &Value) -> Result<Value> {
    let root = required_root(body)?;
    let requested_remote = parse_optional_string(body, "remote")?;
    let policy = CachePolicy::from_force_refresh(parse_optional_bool(body, "forceRefresh")?);

    let remotes = discover_github_remotes(root)?;
    let selected = if requested_remote.is_some() {
        require_remote(&remotes, requested_remote.as_deref())?.clone()
    } else if let Some(found) = select_remote(&remotes, None) {
        found.clone()
    } else {
        return Ok(serde_json::to_value(GitHubBranchStatusResponse {
            open_pull: None,
            checks: GitHubChecksSummary::empty(),
            new_pr_url: String::new(),
            rate_limit: None,
        })?);
    };

    let branch = match parse_optional_string(body, "branch")? {
        Some(b) => Some(b),
        None => git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
    };
    let sha = match parse_optional_string(body, "sha")? {
        Some(s) => Some(s),
        None => git(root, &["rev-parse", "--verify", "HEAD"])
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
    };
    if let Some(ref_str) = &sha {
        ensure!(
            ref_str.len() <= 128
                && !ref_str
                    .chars()
                    .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '?' | '#' | '\\')),
            "字段 sha 无效"
        );
    }

    let cred = resolve_credential(st, policy)?;
    let cache_key = format!(
        "branch_status:{}:{}:{}:{}:{}",
        cred.fingerprint,
        selected.owner,
        selected.repo,
        branch.as_deref().unwrap_or(""),
        sha.as_deref().unwrap_or("")
    );
    if policy == CachePolicy::UseCache
        && let Some(cached) = st.github.get_response(&cache_key)
    {
        return Ok(cached);
    }

    let agent = build_http_agent();
    let default_branch = resolve_default_branch(&agent, st, root, &cred, &selected, policy);
    let new_pr_url = build_new_pr_url(
        &selected.owner,
        &selected.repo,
        default_branch.as_deref(),
        branch.as_deref(),
    );

    let (pull_res, checks_res) = std::thread::scope(|scope| {
        let pull_h = scope.spawn(|| match branch.as_deref() {
            Some(branch_name) => {
                find_open_pull_for_branch(&agent, st, &cred, &selected, &remotes, branch_name)
            }
            None => Ok((None, None)),
        });
        let checks_h = scope.spawn(|| match sha.as_deref() {
            Some(commit_sha) => fetch_commit_checks(
                &agent,
                st,
                &cred,
                &selected.owner,
                &selected.repo,
                commit_sha,
            ),
            None => Ok((GitHubChecksSummary::empty(), None, true)),
        });
        (
            pull_h.join().expect("github branch pull thread panicked"),
            checks_h.join().expect("github branch checks thread panicked"),
        )
    });

    let (open_pull, mut rate_limit) = pull_res.map_err(ApiError::into_anyhow)?;
    let checks = match checks_res {
        Ok((summary, rl, ref_missing)) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, rl);
            if ref_missing
                && let Some(pr) = open_pull.as_ref()
                && !pr.head_sha.is_empty()
                && Some(pr.head_sha.as_str()) != sha.as_deref()
            {
                match fetch_commit_checks(
                    &agent,
                    st,
                    &cred,
                    &selected.owner,
                    &selected.repo,
                    &pr.head_sha,
                ) {
                    Ok((pr_checks, rl2, _)) => {
                        rate_limit = pick_freshest_rate_limit(rate_limit, rl2);
                        pr_checks
                    }
                    Err(err) if err.rate_limited => return Err(err.into_anyhow()),
                    Err(err) => {
                        rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
                        summary
                    }
                }
            } else {
                summary
            }
        }
        Err(err) if err.rate_limited => return Err(err.into_anyhow()),
        Err(err) => {
            rate_limit = pick_freshest_rate_limit(rate_limit, err.rate_limit);
            GitHubChecksSummary::empty()
        }
    };

    let out = serde_json::to_value(GitHubBranchStatusResponse {
        open_pull,
        checks,
        new_pr_url,
        rate_limit,
    })?;
    st.github
        .set_response(cache_key, out.clone(), DETAIL_CACHE_TTL);
    Ok(out)
}

/// Dispatches a `/github/*` JSON RPC route.
pub(crate) fn handle_route(st: &State, route: &str, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    match route {
        AUTH_STATUS_ROUTE => handle_auth_status(st, body),
        AUTH_CONFIG_ROUTE => handle_auth_config(st, body),
        REPO_ROUTE => handle_repo(st, body),
        PULLS_ROUTE => handle_pulls(st, body),
        PULL_DETAIL_ROUTE => handle_pull_detail(st, body),
        ISSUES_ROUTE => handle_issues(st, body),
        ISSUE_DETAIL_ROUTE => handle_issue_detail(st, body),
        BRANCH_STATUS_ROUTE => handle_branch_status(st, body),
        _ => bail!("不支持的 GitHub 路由 {route}"),
    }
}
