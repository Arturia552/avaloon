use super::{PROTOCOL_VERSION, storage};
use crate::{
    AgentConfig, State,
    process::AgentSession,
    prompts::context::{ContextSnapshot, ContextWindow},
};
use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeContextSnapshot {
    #[serde(default)]
    repo_memory: Option<BTreeMap<String, String>>,
    #[serde(default)]
    canvases: Option<BTreeMap<String, String>>,
}

pub(crate) const NATIVE_DIRECT_PROTOCOL_VERSION: i64 = -1;

fn explicit_setting(value: Option<&str>) -> Option<&str> {
    value.filter(|v| !v.is_empty() && *v != "default")
}

fn non_empty_auto_title(usage: &Value) -> Option<String> {
    usage["autoTitle"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

#[derive(Default)]
pub(super) struct Session {
    pub thread: Option<String>,
    pub last_message_id: i64,
    pub seen_capsule_version: i64,
    pub provider: String,
    pub usage: Value,
    pub session_model: Option<String>,
    pub observed_session_model: Option<Option<String>>,
    pub auto_title: Option<String>,
    pub model_override: bool,
    pub effort_override: bool,
    pub native_repo_memories: BTreeMap<String, String>,
    pub native_repo_memory_tracked: bool,
    pub native_canvases: BTreeMap<String, String>,
    pub native_canvases_tracked: bool,
}

struct CommittedSessionMeta {
    usage: Value,
    session_model: Option<String>,
    model_override: bool,
    effort_override: bool,
}

impl Session {
    fn from_saved(db: &Connection, id: &str, saved: storage::CoordinatorState) -> Result<Self> {
        let usage =
            storage::load_usage(db, id, &saved.provider, &saved.thread)?.unwrap_or_default();
        let session_model = explicit_setting(usage["sessionModel"].as_str())
            .map(str::to_owned)
            .or_else(|| explicit_setting(saved.model.as_deref()).map(str::to_owned));
        let auto_title = non_empty_auto_title(&usage);
        let seen_capsule_version = usage["seenCapsuleVersion"].as_i64().unwrap_or(0).max(0);
        let model_override = usage["modelOverride"] == true;
        let effort_override = usage["effortOverride"] == true;
        let (
            native_repo_memories,
            native_repo_memory_tracked,
            native_canvases,
            native_canvases_tracked,
        ) = if saved.protocol_version == NATIVE_DIRECT_PROTOCOL_VERSION {
            let parsed = serde_json::from_value::<NativeContextSnapshot>(saved.context_snapshot)
                .unwrap_or_default();
            let tracked_memory = parsed.repo_memory.is_some();
            let tracked_canvases = parsed.canvases.is_some();
            (
                parsed.repo_memory.unwrap_or_default(),
                tracked_memory,
                parsed.canvases.unwrap_or_default(),
                tracked_canvases,
            )
        } else {
            (BTreeMap::new(), false, BTreeMap::new(), false)
        };
        Ok(Self {
            thread: Some(saved.thread),
            last_message_id: saved.last_message_id.max(0),
            seen_capsule_version,
            provider: saved.provider,
            usage,
            session_model,
            observed_session_model: None,
            auto_title,
            model_override,
            effort_override,
            native_repo_memories,
            native_repo_memory_tracked,
            native_canvases,
            native_canvases_tracked,
        })
    }

    pub fn load(
        db: &Connection,
        id: &str,
        source: i64,
        lead: &AgentConfig,
    ) -> Result<(Self, Option<ContextSnapshot>)> {
        let Some(saved) = storage::load(db, id)? else {
            return Ok((Self::default(), None));
        };
        if !saved.valid
            || saved.provider != lead.provider
            || saved.model != lead.model
            || saved.protocol_version != PROTOCOL_VERSION
            || saved.last_message_id >= source
            || uuid::Uuid::parse_str(&saved.thread).is_err()
        {
            return Ok((Self::default(), None));
        }
        let Ok(snapshot) = serde_json::from_value(saved.context_snapshot.clone()) else {
            return Ok((Self::default(), None));
        };
        Ok((Self::from_saved(db, id, saved)?, Some(snapshot)))
    }

    fn native_auto_title(
        db: &Connection,
        id: &str,
        saved: &storage::CoordinatorState,
    ) -> Result<Option<String>> {
        if saved.protocol_version != NATIVE_DIRECT_PROTOCOL_VERSION {
            return Ok(None);
        }
        Ok(
            storage::load_usage(db, id, &saved.provider, &saved.thread)?
                .as_ref()
                .and_then(non_empty_auto_title),
        )
    }

    pub fn load_native(
        db: &Connection,
        id: &str,
        source: i64,
        lead: &AgentConfig,
    ) -> Result<Self> {
        let Some(saved) = storage::load(db, id)? else {
            return Ok(Self::default());
        };
        if !saved.valid
            || saved.provider != lead.provider
            || saved.protocol_version != NATIVE_DIRECT_PROTOCOL_VERSION
            || saved.last_message_id >= source
            || uuid::Uuid::parse_str(&saved.thread).is_err()
        {
            return Ok(Self {
                auto_title: Self::native_auto_title(db, id, &saved)?,
                ..Self::default()
            });
        }
        let changed =
            explicit_setting(saved.model.as_deref()) != explicit_setting(lead.model.as_deref());
        let mut session = Self::from_saved(db, id, saved)?;
        if changed {
            session.usage = Value::Null;
        }
        Ok(session)
    }

    pub fn load_native_auto_title(db: &Connection, id: &str) -> Result<Option<String>> {
        let Some(saved) = storage::load(db, id)? else {
            return Ok(None);
        };
        Self::native_auto_title(db, id, &saved)
    }

    fn window_at(&self, now: i64) -> ContextWindow {
        ContextWindow::read(
            &self.usage,
            &self.provider,
            self.thread.as_deref(),
            self.session_model.as_deref(),
            now,
        )
    }

    pub fn window(&self) -> ContextWindow {
        self.window_at(crate::state::now())
    }

    pub fn window_for(&self, lead: &AgentConfig) -> ContextWindow {
        let model = explicit_setting(lead.model.as_deref());
        if self.provider != lead.provider
            || self.model_override != model.is_some()
            || model.is_some_and(|m| self.usage["model"] != m)
        {
            return ContextWindow::default();
        }
        self.window()
    }

    pub fn allows_hot_capsule_extract(&self, now_ms: i64) -> bool {
        self.window_at(now_ms).allows_hot_capsule_extract()
    }

    pub fn mode(&self) -> AgentSession<'_> {
        match &self.thread {
            Some(thread) => AgentSession::Resume {
                thread,
                session_model: self.session_model.as_deref(),
                model_override: self.model_override,
                effort_override: self.effort_override,
            },
            None => AgentSession::New,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "commits coordinator thread and usage metadata with explicit identifiers"
    )]
    fn commit_state_fields(
        &self,
        db: &Connection,
        id: &str,
        token: &str,
        last_message_id: i64,
        lead: &AgentConfig,
        protocol_version: i64,
        context_snapshot: Value,
    ) -> Result<Option<CommittedSessionMeta>> {
        let Some(thread) = &self.thread else {
            return Ok(None);
        };
        let state = storage::CoordinatorState {
            provider: lead.provider.clone(),
            model: lead.model.clone(),
            thread: thread.clone(),
            protocol_version,
            last_message_id,
            context_snapshot,
            valid: true,
        };
        ensure!(storage::commit(db, id, token, &state)?, "分析已被替换");
        let explicit_model = explicit_setting(lead.model.as_deref());
        let explicit_effort = explicit_setting(lead.effort.as_deref());
        let session_model = match &self.observed_session_model {
            Some(observed) => observed.clone(),
            None => explicit_model.map(str::to_owned).or_else(|| {
                if lead.provider == "codex" || self.model_override {
                    None
                } else {
                    self.session_model.clone()
                }
            }),
        };

        let model_override = explicit_model.is_some();
        let effort_override = explicit_effort.is_some();
        let mut usage = json!({
            "used": self.usage["used"],
            "size": self.usage["size"],
            "updatedAt": self.usage["sampledAt"],
            "sampledAt": self.usage["sampledAt"],
            "source": self.usage["source"],
            "origin": self.usage["origin"],
            "provider": self.usage["provider"],
            "model": self.usage["model"],
            "thread": self.usage["thread"],
            "turnId": self.usage["turnId"],
            "sessionModel": session_model,
            "modelOverride": model_override,
            "effortOverride": effort_override,
        });
        if protocol_version == NATIVE_DIRECT_PROTOCOL_VERSION {
            if let Some(auto_title) = self
                .auto_title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                usage["autoTitle"] = json!(auto_title);
            }
            if self.seen_capsule_version > 0 {
                usage["seenCapsuleVersion"] = json!(self.seen_capsule_version);
            }
        }
        ensure!(
            storage::save_usage(db, id, token, &lead.provider, thread, &usage)?,
            "分析已被替换"
        );
        Ok(Some(CommittedSessionMeta {
            usage,
            session_model,
            model_override,
            effort_override,
        }))
    }

    pub fn commit_coordinator_turn(
        &mut self,
        db: &Connection,
        session_id: &str,
        token: &str,
        last_message_id: i64,
        lead: &AgentConfig,
        snapshot: &ContextSnapshot,
    ) -> Result<()> {
        if let Some(meta) = self.commit_state_fields(
            db,
            session_id,
            token,
            last_message_id,
            lead,
            PROTOCOL_VERSION,
            serde_json::to_value(snapshot)?,
        )? {
            self.last_message_id = last_message_id;
            self.provider.clone_from(&lead.provider);
            self.usage = meta.usage;
            self.session_model = meta.session_model;
            self.model_override = meta.model_override;
            self.effort_override = meta.effort_override;
        }
        Ok(())
    }

    pub fn commit_native_turn(
        &mut self,
        db: &Connection,
        session_id: &str,
        token: &str,
        last_message_id: i64,
        lead: &AgentConfig,
    ) -> Result<()> {
        if self.thread.is_none() {
            return Ok(());
        }
        let snapshot = json!({
            "repoMemory": &self.native_repo_memories,
            "canvases": &self.native_canvases,
        });
        if let Some(meta) = self.commit_state_fields(
            db,
            session_id,
            token,
            last_message_id,
            lead,
            NATIVE_DIRECT_PROTOCOL_VERSION,
            snapshot,
        )? {
            self.last_message_id = last_message_id;
            self.provider.clone_from(&lead.provider);
            self.usage = meta.usage;
            self.session_model = meta.session_model;
            self.model_override = meta.model_override;
            self.effort_override = meta.effort_override;
            self.native_repo_memory_tracked = true;
            self.native_canvases_tracked = true;
        }
        Ok(())
    }
}

pub(crate) fn cleanup(st: &State, removed: Option<(String, String)>) {
    if let Some((provider, thread)) = removed
        && provider == "antigravity"
    {
        st.agent.clean_agy_conversations(&[thread]);
    }
}
