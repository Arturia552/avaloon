use crate::{
    app_server, process,
    state::{State, now},
};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::ErrorKind,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

const CACHE_TTL_MS: i64 = 60_000;
const CLI_TIMEOUT: Duration = Duration::from_secs(10);
const AGY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FetchMode {
    Cached,
    Force,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum QuotaProvider {
    Codex,
    Antigravity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QuotaStatus {
    Ready,
    NotInstalled,
    Unauthenticated,
    ApiKey,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QuotaSource {
    Live,
    Cache,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuotaWindow {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub remaining_percent: u8,
    pub resets_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_seconds: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderQuota {
    pub provider: QuotaProvider,
    pub status: QuotaStatus,
    pub account_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<QuotaSource>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stale: bool,
    pub fetched_at: i64,
    pub windows: Vec<QuotaWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuotaSnapshot {
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
    pub providers: Vec<ProviderQuota>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(PartialEq, Eq)]
enum Account {
    ChatGpt(Option<[u8; 32]>),
    ApiKey,
    External,
    SignedOut,
}

fn parse_account(result: &Value) -> Option<Account> {
    let account = result.get("account")?;
    if account.is_null() {
        return Some(if result["requiresOpenaiAuth"] == false {
            Account::External
        } else {
            Account::SignedOut
        });
    }
    match account["type"].as_str()? {
        "apiKey" => Some(Account::ApiKey),
        "amazonBedrock" => Some(Account::External),
        "chatgpt" => {
            let key = account["email"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|email| {
                    let mut hash = Sha256::new();
                    hash.update(email.as_bytes());
                    hash.update([0]);
                    hash.update(account["planType"].as_str().unwrap_or_default().as_bytes());
                    hash.finalize().into()
                });
            Some(Account::ChatGpt(key))
        }
        _ => None,
    }
}

impl ProviderQuota {
    fn unavailable(status: QuotaStatus, account_ready: bool, message: &str) -> Self {
        Self {
            provider: QuotaProvider::Codex,
            status,
            account_ready,
            source: None,
            stale: false,
            fetched_at: now(),
            windows: Vec::new(),
            message: Some(message.into()),
        }
    }

    fn live(provider: QuotaProvider, windows: Vec<QuotaWindow>) -> Self {
        Self {
            provider,
            status: QuotaStatus::Ready,
            account_ready: true,
            source: Some(QuotaSource::Live),
            stale: false,
            fetched_at: now(),
            windows,
            message: None,
        }
    }

    fn valid_until(&self) -> i64 {
        self.windows
            .iter()
            .filter_map(|w| w.resets_at)
            .fold(self.fetched_at.saturating_add(CACHE_TTL_MS), i64::min)
    }

    fn valid_at(&self, time: i64) -> bool {
        self.fetched_at <= time && time < self.valid_until()
    }
}

#[derive(Default)]
struct Cached {
    account: Option<Account>,
    quota: Option<ProviderQuota>,
    revision: u64,
}

impl Cached {
    fn invalidate(&mut self) {
        self.account = None;
        self.quota = None;
        self.revision += 1;
    }

    fn set_account(&mut self, account: Account) -> bool {
        let changed = self.account.as_ref().is_some_and(|old| old != &account);
        if changed || matches!(account, Account::ChatGpt(None)) {
            self.quota = None;
        }
        self.account = Some(account);
        changed
    }

    fn fresh(&self) -> Option<ProviderQuota> {
        self.quota
            .as_ref()
            .filter(|q| q.valid_at(now()) && !q.stale)
            .cloned()
    }

    fn limits(&mut self, result: Option<&Value>) -> ProviderQuota {
        let quota = if let Some(windows) = result.and_then(parse_limits) {
            ProviderQuota::live(QuotaProvider::Codex, windows)
        } else if let Some(mut cached) = self.quota.take().filter(|q| q.valid_at(now())) {
            cached.source = Some(QuotaSource::Cache);
            cached.stale = true;
            cached.message = Some("Codex 额度刷新失败".into());
            cached
        } else {
            return ProviderQuota::unavailable(QuotaStatus::Error, true, "无法获取 Codex 额度");
        };
        self.quota = Some(quota.clone());
        quota
    }

    fn notification(&mut self, method: &str, params: &Value) -> bool {
        match method {
            "account/rateLimits/updated" if matches!(self.account, Some(Account::ChatGpt(_))) => {
                let bucket = &params["rateLimits"];
                let id = limit_id(bucket);
                let Some(mut windows) = parse_bucket(id, bucket) else {
                    return false;
                };
                let mut fetched_at = now();
                let mut stale = false;
                if let Some(previous) = self.quota.as_ref().filter(|q| q.valid_at(fetched_at)) {
                    for w in &previous.windows {
                        if w.id.rsplit_once(':').is_some_and(|(key, _)| key != id) {
                            windows.push(w.clone());
                            fetched_at = previous.fetched_at;
                            stale = previous.stale;
                        }
                    }
                }
                sort_windows(&mut windows);
                self.quota = (!windows.is_empty()).then(|| {
                    let mut quota = ProviderQuota::live(QuotaProvider::Codex, windows);
                    quota.fetched_at = fetched_at;
                    quota.stale = stale;
                    quota
                });
                self.revision += 1;
            }
            _ => return false,
        }
        true
    }
}

#[derive(Default)]
pub(crate) struct QuotaCache {
    refresh: tokio::sync::Mutex<()>,
    session: Mutex<Option<Arc<Session>>>,
}

struct Session {
    state: Weak<State>,
    config: app_server::Config,
    client: app_server::Client,
    cache: Mutex<Cached>,
}

impl QuotaCache {
    pub(crate) fn cached_low_quota(&self, threshold_percent: u8) -> bool {
        let current = self.session.lock().expect("quota session lock");
        let Some(session) = current.as_ref() else {
            return false;
        };
        let cache = session.cache.lock().expect("quota cache lock");
        cache
            .quota
            .as_ref()
            .is_some_and(|quota| provider_quota_is_low(quota, threshold_percent))
    }

    pub(crate) fn invalidate(&self) {
        let current = self.session.lock().expect("quota session lock");
        if let Some(session) = current.as_ref() {
            session.cache.lock().expect("quota cache lock").invalidate();
        }
    }

    fn cached_fresh(&self, config: &app_server::Config) -> Option<ProviderQuota> {
        let current = self.session.lock().expect("quota session lock");
        let session = current.as_ref().filter(|s| s.config == *config)?;
        let cache = session.cache.lock().expect("quota cache lock");
        cache.fresh()
    }

    pub(crate) async fn fetch_async(&self, st: &Arc<State>, mode: FetchMode) -> ProviderQuota {
        let _refresh = self.refresh.lock().await;
        let config = st.agent.codex_config();
        if mode == FetchMode::Cached
            && let Some(quota) = self.cached_fresh(&config)
        {
            return quota;
        }
        match self.session(st, config).await {
            Ok(session) => session.refresh(mode).await,
            Err(app_server::Error::NotInstalled) => {
                ProviderQuota::unavailable(QuotaStatus::NotInstalled, false, "未安装 Codex CLI")
            }
            Err(_) => ProviderQuota::unavailable(QuotaStatus::Error, false, "Codex 服务不可用"),
        }
    }

    async fn session(
        &self,
        st: &Arc<State>,
        config: app_server::Config,
    ) -> Result<Arc<Session>, app_server::Error> {
        let result = st.app_servers.connect(config.clone()).await;
        let mut current = self.session.lock().expect("quota session lock");
        let client = match result {
            Ok(client) => client,
            Err(err) => {
                *current = None;
                return Err(err);
            }
        };
        if let Some(session) = current.as_ref()
            && session.client.same_connection(&client)
        {
            return Ok(session.clone());
        }
        let session = Arc::new(Session {
            state: Arc::downgrade(st),
            config,
            client,
            cache: Mutex::default(),
        });
        *current = Some(session.clone());
        Ok(session)
    }

    pub(crate) fn notification(
        &self,
        config: &app_server::Config,
        source: &app_server::Client,
        message: &app_server::Message,
    ) {
        let st = {
            let current = self.session.lock().expect("quota session lock");
            let Some(session) = current.as_ref().filter(|s| s.config == *config) else {
                return;
            };
            let Some(st) = session.state.upgrade() else {
                return;
            };
            if message.method == "account/updated" {
                drop(current);
                crate::auth::on_auth_changed(&st, crate::auth::AuthProvider::Codex);
                return;
            }
            let mut cache = session.cache.lock().expect("quota cache lock");
            if message.method == "account/rateLimits/updated"
                && !session.client.same_connection(source)
            {
                // Policy processes can still be using the previous account. Re-read on the quota client.
                cache.quota = None;
                cache.revision += 1;
            } else if !cache.notification(&message.method, &message.params) {
                return;
            }
            st
        };
        st.notify("quota");
    }
}

impl Session {
    async fn refresh(&self, mode: FetchMode) -> ProviderQuota {
        for _ in 0..2 {
            let revision = {
                let cache = self.cache.lock().expect("quota cache lock");
                if mode == FetchMode::Cached
                    && let Some(quota) = cache.fresh()
                {
                    return quota;
                }
                cache.revision
            };
            let account = self
                .client
                .request("account/read", json!({"refreshToken": false}), CLI_TIMEOUT)
                .await
                .ok()
                .as_ref()
                .and_then(parse_account);
            {
                let mut cache = self.cache.lock().expect("quota cache lock");
                if revision != cache.revision {
                    continue;
                }
                let Some(account) = account else {
                    cache.invalidate();
                    return ProviderQuota::unavailable(
                        QuotaStatus::Error,
                        false,
                        "无法读取 Codex 账号",
                    );
                };
                let _ = cache.set_account(account);
                match cache.account {
                    Some(Account::ChatGpt(_)) => {}
                    Some(Account::ApiKey) => {
                        return ProviderQuota::unavailable(
                            QuotaStatus::ApiKey,
                            true,
                            "API Key 按量模式无订阅额度",
                        );
                    }
                    Some(Account::External) => {
                        return ProviderQuota::unavailable(
                            QuotaStatus::Error,
                            true,
                            "当前提供商没有 Codex 订阅额度",
                        );
                    }
                    _ => {
                        return ProviderQuota::unavailable(
                            QuotaStatus::Unauthenticated,
                            false,
                            "需运行 codex login 登录",
                        );
                    }
                }
            }
            let result = self
                .client
                .request("account/rateLimits/read", json!({}), CLI_TIMEOUT)
                .await;
            let mut cache = self.cache.lock().expect("quota cache lock");
            // A notification can invalidate the account or supersede this response.
            if revision != cache.revision {
                if let Some(quota) = cache.fresh() {
                    return quota;
                }
                continue;
            }
            if let Err(app_server::Error::Rpc(err)) = &result {
                if matches!(err.code, 401 | 403) {
                    cache.invalidate();
                    return ProviderQuota::unavailable(
                        QuotaStatus::Unauthenticated,
                        false,
                        "Codex 登录已失效",
                    );
                }
                if err.data["reason"] == "usageUnavailable" {
                    cache.quota = None;
                    return ProviderQuota::unavailable(
                        QuotaStatus::Error,
                        true,
                        "当前提供商没有 Codex 订阅额度",
                    );
                }
            }
            return cache.limits(result.ok().as_ref());
        }
        ProviderQuota::unavailable(QuotaStatus::Error, false, "Codex 账号已变化，请刷新")
    }
}

fn limit_id(bucket: &Value) -> &str {
    bucket["limitId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("codex")
}

fn parse_bucket(id: &str, bucket: &Value) -> Option<Vec<QuotaWindow>> {
    if bucket.get("primary").is_none() && bucket.get("secondary").is_none() {
        return None;
    }
    let mut windows = Vec::new();
    let group = (id != "codex").then(|| {
        bucket["limitName"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned()
    });
    for (name, label) in [("primary", "主窗口"), ("secondary", "次级窗口")] {
        let value = &bucket[name];
        if value.is_null() {
            continue;
        }
        let used = value["usedPercent"].as_f64()?;
        let window_seconds = value["windowDurationMins"]
            .as_u64()
            .filter(|m| *m > 0)
            .and_then(|m| m.checked_mul(60));
        let resets_at = value["resetsAt"]
            .as_i64()
            .filter(|s| *s > 0)
            .and_then(|s| Timestamp::from_second(s).ok())
            .map(Timestamp::as_millisecond);
        windows.push(QuotaWindow {
            id: format!("{id}:{name}"),
            label: window_seconds
                .map(format_window_label)
                .unwrap_or_else(|| label.into()),
            group: group.clone(),
            remaining_percent: used_to_remaining(used),
            resets_at,
            window_seconds,
        });
    }
    Some(windows)
}

fn parse_limits(result: &Value) -> Option<Vec<QuotaWindow>> {
    let mut windows = Vec::new();
    if let Some(buckets) = result["rateLimitsByLimitId"].as_object() {
        for (id, bucket) in buckets {
            if let Some(group) = parse_bucket(id, bucket) {
                windows.extend(group);
            }
        }
    } else {
        let bucket = &result["rateLimits"];
        windows = parse_bucket(limit_id(bucket), bucket)?;
    }
    sort_windows(&mut windows);
    (!windows.is_empty()).then_some(windows)
}

fn format_window_label(seconds: u64) -> String {
    if seconds == 0 {
        return "限额".to_owned();
    }
    if seconds.is_multiple_of(86_400) {
        let days = seconds / 86_400;
        return if days == 1 {
            "每日".to_owned()
        } else {
            format!("{days}天")
        };
    }
    if seconds.is_multiple_of(3_600) {
        let hours = seconds / 3_600;
        return format!("{hours}小时");
    }
    let mins = (seconds / 60).max(1);
    format!("{mins}分钟")
}

fn used_to_remaining(used_percent: f64) -> u8 {
    (100.0 - used_percent).clamp(0.0, 100.0).round() as u8
}

fn fraction_to_remaining(fraction: f64) -> u8 {
    (fraction * 100.0).clamp(0.0, 100.0).round() as u8
}

fn sort_windows(windows: &mut [QuotaWindow]) {
    windows.sort_by_key(|w| (w.window_seconds.unwrap_or(u64::MAX), w.id.clone()));
}

pub(crate) struct AntigravityCache {
    events: tokio::sync::broadcast::Sender<String>,
    refresh: tokio::sync::Mutex<()>,
    round: Mutex<Arc<tokio::sync::OnceCell<ProviderQuota>>>,
    latest: Mutex<Option<ProviderQuota>>,
    revision: AtomicU64,
}

impl AntigravityCache {
    pub(crate) fn cached_low_quota(&self, threshold_percent: u8) -> bool {
        let latest = self.latest.lock().expect("Antigravity quota lock");
        latest
            .as_ref()
            .is_some_and(|quota| provider_quota_is_low(quota, threshold_percent))
    }

    pub(crate) fn new(events: tokio::sync::broadcast::Sender<String>) -> Self {
        Self {
            events,
            refresh: Default::default(),
            round: Default::default(),
            latest: Default::default(),
            revision: AtomicU64::new(0),
        }
    }

    pub(crate) fn invalidate(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        *self.latest.lock().expect("Antigravity quota lock") = None;
        *self.round.lock().expect("Antigravity round lock") = Arc::default();
    }

    pub(crate) fn begin_acp_refresh(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        let guard = self.refresh.try_lock().ok()?;
        let latest = self.latest.lock().expect("Antigravity quota lock");
        if latest
            .as_ref()
            .is_some_and(|q| !q.stale && q.valid_at(now()))
        {
            return None;
        }
        Some(guard)
    }

    pub(crate) fn update(&self, data: &Value) -> Result<()> {
        let quota = normalize_antigravity_usage(data)?;
        *self.latest.lock().expect("Antigravity quota lock") = Some(quota);
        let _ = self.events.send("quota".to_owned());
        Ok(())
    }

    pub(crate) async fn fetch_async<F>(
        &self,
        mode: FetchMode,
        query: impl FnOnce() -> F,
    ) -> ProviderQuota
    where
        F: Future<Output = ProviderQuota>,
    {
        let round = self.round.lock().expect("Antigravity round lock").clone();
        round
            .get_or_init(|| async {
                let quota = self.fetch_once_async(mode, query).await;
                // Only callers already holding this round share its result, including failures.
                *self.round.lock().expect("Antigravity round lock") = Arc::default();
                quota
            })
            .await
            .clone()
    }

    async fn fetch_once_async<F>(
        &self,
        mode: FetchMode,
        query: impl FnOnce() -> F,
    ) -> ProviderQuota
    where
        F: Future<Output = ProviderQuota>,
    {
        let (_refresh, waited) = match self.refresh.try_lock() {
            Ok(guard) => (guard, false),
            Err(_) => (self.refresh.lock().await, true),
        };
        let (previous, revision) = {
            let latest = self.latest.lock().expect("Antigravity quota lock");
            let revision = self.revision.load(Ordering::SeqCst);
            match latest.clone() {
                Some(quota)
                    if (mode == FetchMode::Cached || waited)
                        && !quota.stale
                        && quota.valid_at(now()) =>
                {
                    return quota;
                }
                previous => (previous, revision),
            }
        };

        let mut quota = query().await;
        let mut latest = self.latest.lock().expect("Antigravity quota lock");
        if self.revision.load(Ordering::SeqCst) != revision {
            return latest.clone().unwrap_or(quota);
        }
        // A newer session update supersedes this refresh.
        if *latest != previous
            && let Some(current) = latest.as_ref()
        {
            return current.clone();
        }
        if quota.status == QuotaStatus::Error
            && let Some(mut cached) = previous.filter(|q| q.valid_at(now()))
        {
            cached.source = Some(QuotaSource::Cache);
            cached.stale = true;
            cached.message = quota.message;
            quota = cached;
        }
        *latest = (quota.status == QuotaStatus::Ready).then(|| quota.clone());
        quota
    }
}

fn short_agy_group(name: &str) -> String {
    match name.trim() {
        "Gemini Models" => "Gemini".to_owned(),
        "Claude and GPT models" => "Claude / GPT".to_owned(),
        other => other.to_owned(),
    }
}

fn agy_window_meta(window: &str, name: &str) -> (String, Option<u64>) {
    match window {
        "5h" => ("5小时".to_owned(), Some(5 * 3_600)),
        "weekly" => ("周限额".to_owned(), Some(7 * 86_400)),
        _ => (name.trim().to_owned(), None),
    }
}

pub(crate) fn normalize_antigravity_usage(data: &Value) -> Result<ProviderQuota> {
    let groups: &[Value] = match &data["groups"] {
        Value::Array(groups) => groups,
        Value::Null
            if data["description"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()) =>
        {
            &[]
        }
        _ => anyhow::bail!("Antigravity 响应缺少分组数据"),
    };
    let mut windows = Vec::new();
    for (g_idx, group) in groups.iter().enumerate() {
        let group_name = group["name"]
            .as_str()
            .map(short_agy_group)
            .filter(|s| !s.is_empty());
        let mut group_windows = Vec::new();
        if group["buckets"].is_null() && group_name.is_some() {
            continue;
        }
        let buckets = group["buckets"]
            .as_array()
            .context("Antigravity 额度窗口无效")?;
        for (b_idx, bucket) in buckets.iter().enumerate() {
            ensure!(bucket.is_object(), "Antigravity 额度窗口无效");
            if bucket["remaining_fraction"].is_null() {
                continue;
            }
            let fraction = bucket["remaining_fraction"]
                .as_f64()
                .context("Antigravity 剩余额度无效")?;
            let id = bucket["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("agy-{g_idx}-{b_idx}"));
            let window_key = bucket["window"].as_str().unwrap_or_default();
            let raw_name = bucket["name"].as_str().unwrap_or("限额");
            let (label, window_seconds) = agy_window_meta(window_key, raw_name);
            let resets_at = bucket["reset_time"]
                .as_str()
                .and_then(|s| s.trim().parse::<Timestamp>().ok())
                .map(Timestamp::as_millisecond)
                .filter(|&ts| ts > 0);
            group_windows.push(QuotaWindow {
                id,
                label,
                group: group_name.clone(),
                remaining_percent: fraction_to_remaining(fraction),
                resets_at,
                window_seconds,
            });
        }
        sort_windows(&mut group_windows);
        windows.extend(group_windows);
    }
    let mut quota = ProviderQuota::live(QuotaProvider::Antigravity, windows);
    if quota.windows.is_empty() {
        let message = data["description"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Antigravity 账号已就绪，当前未提供额度数值");
        quota.message = Some(message.to_owned());
    }
    Ok(quota)
}

fn looks_unauthenticated(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("not logged in")
        || lower.contains("not signed in")
        || lower.contains("not authenticated")
        || lower.contains("authentication required")
        || lower.contains("unauthenticated")
        || lower.contains("unauthorized")
        || lower.contains("login")
        || lower.contains("sign in")
        || msg.contains("未登录")
}

fn is_agy_not_installed(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<process::antigravity::Error>(),
            Some(process::antigravity::Error::NotInstalled)
        ) || cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == ErrorKind::NotFound)
    })
}

fn is_agy_timeout(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<process::antigravity::Error>(),
            Some(process::antigravity::Error::Timeout)
        ) || cause.is::<tokio::time::error::Elapsed>()
    })
}

fn antigravity_quota(result: Result<Value>) -> ProviderQuota {
    let (status, message) = match result.and_then(|data| normalize_antigravity_usage(&data)) {
        Ok(quota) => return quota,
        Err(e) if is_agy_not_installed(&e) => {
            (QuotaStatus::NotInstalled, "未安装 Antigravity CLI")
        }
        Err(e) if is_agy_timeout(&e) => (QuotaStatus::Error, "Antigravity 额度查询超时"),
        Err(e) if looks_unauthenticated(&format!("{e:#}")) => (
            QuotaStatus::Unauthenticated,
            "请先运行 agy login 登录 Antigravity",
        ),
        Err(_) => (
            QuotaStatus::Error,
            "无法通过 ACP /usage 获取 Antigravity 额度",
        ),
    };
    ProviderQuota {
        provider: QuotaProvider::Antigravity,
        status,
        account_ready: false,
        source: None,
        stale: false,
        fetched_at: now(),
        windows: Vec::new(),
        message: Some(message.into()),
    }
}

fn snapshot(codex: ProviderQuota, antigravity: ProviderQuota) -> QuotaSnapshot {
    let updated_at = codex.fetched_at.max(antigravity.fetched_at);
    let providers = vec![codex, antigravity];
    QuotaSnapshot {
        updated_at,
        valid_until: providers
            .iter()
            .filter(|q| q.status == QuotaStatus::Ready)
            .map(ProviderQuota::valid_until)
            .min(),
        providers,
    }
}

pub(crate) async fn request_async(st: &Arc<State>, body: &Value) -> Result<Value> {
    let mode = if body["force"] == true {
        FetchMode::Force
    } else {
        FetchMode::Cached
    };
    let (codex, agy) = tokio::join!(
        st.app_servers.quota.fetch_async(st, mode),
        st.antigravity_quota.fetch_async(mode, || async move {
            antigravity_quota(st.agent.agy_usage_async(&st.dir, AGY_TIMEOUT).await)
        }),
    );
    Ok(serde_json::to_value(snapshot(codex, agy))?)
}

fn provider_quota_is_low(quota: &ProviderQuota, threshold_percent: u8) -> bool {
    match quota.status {
        QuotaStatus::Ready => {
            !quota.windows.is_empty()
                && quota
                    .windows
                    .iter()
                    .any(|w| w.remaining_percent <= threshold_percent)
        }
        QuotaStatus::Unauthenticated | QuotaStatus::NotInstalled => true,
        QuotaStatus::ApiKey | QuotaStatus::Error => false,
    }
}

/// Non-blocking check against cached provider quota snapshots for low-quota degradation.
pub(crate) fn is_provider_low_quota(st: &State, provider: &str, threshold_percent: u8) -> bool {
    match provider {
        "antigravity" => st.antigravity_quota.cached_low_quota(threshold_percent),
        "codex" => st.app_servers.quota.cached_low_quota(threshold_percent),
        _ => false,
    }
}

pub(crate) fn request(st: &Arc<State>, body: &Value) -> Result<Value> {
    process::runtime()?.block_on(request_async(st, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_antigravity_usage_surfaces_description_when_windows_empty() -> Result<()> {
        for payload in [
            json!({
                "groups": [],
                "description": "  Quota info unavailable  "
            }),
            json!({
                "groups": null,
                "description": "Quota info unavailable"
            }),
            json!({
                "groups": [{
                    "name": "Gemini Models",
                    "buckets": [{
                        "name": "Requests",
                        "window": "Requests",
                        "remaining_count": 12
                    }]
                }],
                "description": "Quota info unavailable"
            }),
        ] {
            let quota = normalize_antigravity_usage(&payload)?;
            assert_eq!(quota.provider, QuotaProvider::Antigravity);
            assert_eq!(quota.status, QuotaStatus::Ready);
            assert!(quota.account_ready);
            assert_eq!(quota.source, Some(QuotaSource::Live));
            assert!(quota.windows.is_empty());
            assert_eq!(quota.message.as_deref(), Some("Quota info unavailable"));
        }
        Ok(())
    }

    #[test]
    fn normalize_antigravity_usage_keeps_default_message_when_description_missing_or_blank()
    -> Result<()> {
        for payload in [
            json!({"groups": []}),
            json!({"groups": [], "description": ""}),
            json!({"groups": [], "description": "   \n\t  "}),
            json!({"groups": [{"name": "Gemini Models", "buckets": []}]}),
        ] {
            let quota = normalize_antigravity_usage(&payload)?;
            assert_eq!(quota.status, QuotaStatus::Ready);
            assert!(quota.windows.is_empty());
            assert_eq!(
                quota.message.as_deref(),
                Some("Antigravity 账号已就绪，当前未提供额度数值")
            );
        }
        Ok(())
    }

    #[test]
    fn normalize_antigravity_usage_prefers_windows_over_description_and_rejects_invalid()
    -> Result<()> {
        let quota = normalize_antigravity_usage(&json!({
            "groups": [{
                "name": "Gemini Models",
                "buckets": [{
                    "name": "Five Hour Limit Remaining",
                    "window": "5h",
                    "remaining_fraction": 0.75
                }]
            }],
            "description": "ignored when windows exist"
        }))?;
        assert_eq!(quota.status, QuotaStatus::Ready);
        assert_eq!(quota.windows.len(), 1);
        assert_eq!(quota.windows[0].group.as_deref(), Some("Gemini"));
        assert_eq!(quota.windows[0].label, "5小时");
        assert_eq!(quota.windows[0].remaining_percent, 75);
        assert_eq!(quota.message, None);

        assert!(normalize_antigravity_usage(&json!({})).is_err());
        assert!(
            normalize_antigravity_usage(&json!({"groups": null, "description": "  "})).is_err()
        );
        assert!(
            normalize_antigravity_usage(&json!({
                "groups": [{"name": "Gemini Models", "buckets": [{"remaining_fraction": "bad"}]}]
            }))
            .is_err()
        );
        Ok(())
    }
}
