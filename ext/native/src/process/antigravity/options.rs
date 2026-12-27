//! ACP session model/effort options parsing, validation, default-options cache, and probe sessions.

use super::{
    protocol::is_rpc_error,
    runner::SessionRunner,
    server::{Config, SessionLease},
    session::{EphemeralCleanup, open_new_session},
    tool_call::push_unique,
};
use super::super::{Cancellation, RoleConfig};
use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Choice {
    pub(super) id: String,
    pub(super) label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct SessionOptions {
    pub(super) models: Vec<Choice>,
    pub(super) efforts: Vec<Choice>,
    #[serde(skip)]
    pub(super) model_config: Option<String>,
    #[serde(skip)]
    pub(super) effort_config: Option<String>,
    #[serde(skip)]
    pub(super) current_model: Option<String>,
    #[serde(skip)]
    pub(super) current_effort: Option<String>,
    #[serde(skip)]
    pub(super) has_models: bool,
    #[serde(skip)]
    pub(super) has_efforts: bool,
}

const DEFAULT_OPTIONS_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptionsCachePolicy {
    UseCache,
    Bypass,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct DefaultOptionsKey {
    pub(super) server: Config,
    pub(super) cwd: std::path::PathBuf,
}

impl DefaultOptionsKey {
    pub(super) fn new(server: &Config, cwd: &Path) -> Self {
        Self {
            server: server.normalized_for_options_cache(),
            cwd: cwd.to_owned(),
        }
    }
}

struct DefaultOptionsState {
    generation: u64,
    ttl: Duration,
    entries: HashMap<DefaultOptionsKey, (Instant, SessionOptions)>,
}

impl Default for DefaultOptionsState {
    fn default() -> Self {
        Self {
            generation: 0,
            ttl: DEFAULT_OPTIONS_TTL,
            entries: HashMap::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct DefaultOptionsCache {
    state: std::sync::Mutex<DefaultOptionsState>,
}

impl DefaultOptionsCache {
    pub(super) fn generation(&self) -> u64 {
        self.state
            .lock()
            .expect("acp default options cache lock poisoned")
            .generation
    }

    pub(super) fn get(&self, key: &DefaultOptionsKey) -> Option<SessionOptions> {
        let mut state = self
            .state
            .lock()
            .expect("acp default options cache lock poisoned");
        let ttl = state.ttl;
        state.entries.retain(|_, (at, _)| at.elapsed() < ttl);
        state.entries.get(key).map(|(_, options)| options.clone())
    }

    pub(super) fn put_if_current(&self, generation: u64, key: DefaultOptionsKey, options: &SessionOptions) {
        if !options.is_cacheable_default_snapshot() {
            return;
        }
        let mut state = self
            .state
            .lock()
            .expect("acp default options cache lock poisoned");
        if state.generation != generation {
            return;
        }
        let ttl = state.ttl;
        state.entries.retain(|_, (at, _)| at.elapsed() < ttl);
        state.entries.insert(key, (Instant::now(), options.clone()));
    }

    pub(super) fn remove(&self, key: &DefaultOptionsKey) {
        self.state
            .lock()
            .expect("acp default options cache lock poisoned")
            .entries
            .remove(key);
    }

    pub(super) fn clear(&self) {
        let mut state = self
            .state
            .lock()
            .expect("acp default options cache lock poisoned");
        state.generation = state.generation.wrapping_add(1);
        state.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn set_ttl(&self, ttl: Duration) {
        self.state
            .lock()
            .expect("acp default options cache lock poisoned")
            .ttl = ttl;
    }
}

pub(super) struct DefaultOptionsContext<'a> {
    pub(super) cache: &'a DefaultOptionsCache,
    pub(super) key: DefaultOptionsKey,
    pub(super) generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModelSelectOutcome {
    Unchanged,
    Switched { refreshed_config: bool },
}

fn ignore_event(_: Value) {}

pub(super) fn snapshot_matches_target(defaults: &SessionOptions, target: Option<&str>) -> bool {
    match target {
        Some(model) => defaults.current_model.as_deref() == Some(model),
        None => defaults.models.is_empty(),
    }
}

pub(super) fn apply_effort_defaults(
    options: &mut SessionOptions,
    defaults: &mut SessionOptions,
    target_known: bool,
    need_default_effort: bool,
    effort: &mut Option<String>,
) -> Result<()> {
    if need_default_effort {
        ensure!(
            target_known || defaults.models.is_empty(),
            "Antigravity 未确认原会话的模型，无法确定默认推理强度"
        );
        *effort = defaults.current_effort.clone();
        ensure!(
            effort.is_some()
                || (defaults.has_efforts
                    && defaults.efforts.is_empty()
                    && options.efforts.is_empty()),
            "Antigravity 未返回所选模型的默认推理强度"
        );
    }
    if !options.has_efforts {
        options.efforts = std::mem::take(&mut defaults.efforts);
        options.effort_config = defaults.effort_config.take();
        options.has_efforts = defaults.has_efforts && (target_known || defaults.models.is_empty());
    }
    Ok(())
}

pub(super) async fn open_probe_session<'a>(
    lease: &'a SessionLease,
    cwd: &Path,
    cancel: &'a Cancellation,
    ephemeral: &mut Vec<String>,
    on_ephemeral: &Option<EphemeralCleanup>,
    allow_rpc_fallback: bool,
    options_cache: Option<&DefaultOptionsContext<'_>>,
) -> Result<Option<(SessionRunner<'a, fn(Value)>, SessionOptions)>> {
    let generation = options_cache.map(|ctx| ctx.cache.generation());
    match open_new_session(lease, cwd, None, None, cancel, on_ephemeral).await {
        Ok(opened) => {
            push_unique(ephemeral, opened.id.clone());
            let (runner, defaults, _, _) =
                opened.into_runner(lease, None, cancel, None, ignore_event as fn(Value));
            if let (Some(ctx), Some(generation)) = (options_cache, generation) {
                ctx.cache
                    .put_if_current(generation, ctx.key.clone(), &defaults);
            }
            Ok(Some((runner, defaults)))
        }
        Err(error) if is_rpc_error(&error) && allow_rpc_fallback => Ok(None),
        Err(error) => Err(error),
    }
}

fn choices(items: &Value, key: &str) -> Vec<Choice> {
    let mut choices = Vec::new();
    for item in items.as_array().into_iter().flatten() {
        let group = item["options"].as_array();
        for option in group.map_or_else(|| std::slice::from_ref(item), Vec::as_slice) {
            if let Some(id) = option[key].as_str() {
                choices.push(Choice {
                    id: id.to_owned(),
                    label: option["name"].as_str().unwrap_or(id).to_owned(),
                });
            }
        }
    }
    choices
}

impl SessionOptions {
    pub(super) fn update(&mut self, response: &Value) {
        let legacy = &response["models"];
        if legacy["availableModels"].is_array() {
            self.models = choices(&legacy["availableModels"], "modelId");
            self.model_config = None;
            self.has_models = true;
        }
        if let Some(model) = legacy["currentModelId"].as_str() {
            self.current_model = Some(model.to_owned());
        }
        let Some(configs) = response["configOptions"].as_array() else {
            return;
        };
        if configs.is_empty() && self.model_config.take().is_some() {
            self.models.clear();
            self.current_model = None;
        }
        self.has_models |= configs.is_empty();
        self.has_efforts = true;
        self.efforts.clear();
        self.effort_config = None;
        self.current_effort = None;
        for option in configs {
            let Some(id) = option["id"].as_str() else {
                continue;
            };
            match option["category"].as_str().unwrap_or(id) {
                "model" => {
                    self.has_models = true;
                    self.models = choices(&option["options"], "value");
                    self.model_config = Some(id.to_owned());
                    if let Some(model) = option["currentValue"].as_str() {
                        self.current_model = Some(model.to_owned());
                    }
                }
                "thought_level" => {
                    self.efforts = choices(&option["options"], "value");
                    self.effort_config = Some(id.to_owned());
                    self.current_effort = option["currentValue"].as_str().map(str::to_owned);
                }
                _ => {}
            }
        }
    }

    pub(super) fn single_model(&self) -> Option<&str> {
        match self.models.as_slice() {
            [only] => Some(only.id.as_str()),
            _ => None,
        }
    }

    pub(super) fn is_cacheable_default_snapshot(&self) -> bool {
        self.has_models
            || self.has_efforts
            || self.current_model.is_some()
            || self.current_effort.is_some()
    }

    pub(crate) fn validate(&self, config: &RoleConfig) -> Result<()> {
        self.validate_model(config.model())?;
        self.validate_effort(config.effort())
    }

    pub(super) fn validate_model(&self, model: Option<&str>) -> Result<()> {
        if let Some(model) = model {
            ensure!(
                self.models.iter().any(|item| item.id == model),
                "Antigravity 模型 {model} 已不可用，请重新选择模型"
            );
        }
        Ok(())
    }

    pub(super) fn validate_effort(&self, effort: Option<&str>) -> Result<()> {
        if let Some(effort) = effort {
            ensure!(
                self.efforts.iter().any(|item| item.id == effort),
                "Antigravity 当前模型不支持推理强度 {effort}，请重新选择推理强度"
            );
        }
        Ok(())
    }
}
