use super::{Analysis, PROTOCOL_VERSION, storage};
use crate::{
    AgentConfig, State,
    process::AgentSession,
    prompts::context::{ContextSnapshot, ContextWindow},
};
use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

pub(crate) const NATIVE_DIRECT_PROTOCOL_VERSION: i64 = -1;

fn explicit_setting(value: Option<&str>) -> Option<&str> {
    value.filter(|v| !v.is_empty() && *v != "default")
}

#[derive(Default)]
pub(super) struct Session {
    pub thread: Option<String>,
    pub usage: Value,
    pub session_model: Option<String>,
    pub observed_session_model: Option<Option<String>>,
    pub model_override: bool,
    pub effort_override: bool,
}

impl Session {
    fn from_saved(db: &Connection, id: &str, saved: storage::CoordinatorState) -> Result<Self> {
        let usage =
            storage::load_usage(db, id, &saved.provider, &saved.thread)?.unwrap_or_default();
        let session_model = explicit_setting(usage["sessionModel"].as_str())
            .map(str::to_owned)
            .or_else(|| explicit_setting(saved.model.as_deref()).map(str::to_owned));
        let model_override = usage["modelOverride"] == true;
        let effort_override = usage["effortOverride"] == true;
        Ok(Self {
            thread: Some(saved.thread),
            usage,
            session_model,
            observed_session_model: None,
            model_override,
            effort_override,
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
            return Ok(Self::default());
        }
        Self::from_saved(db, id, saved)
    }

    pub fn window(&self) -> ContextWindow {
        ContextWindow {
            size: self.usage["size"].as_u64().unwrap_or_default(),
            used: self.usage["used"].as_u64().unwrap_or_default(),
        }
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

    fn commit_state(
        &self,
        db: &Connection,
        analysis: &Analysis,
        lead: &AgentConfig,
        protocol_version: i64,
        context_snapshot: Value,
    ) -> Result<()> {
        let Some(thread) = &self.thread else {
            return Ok(());
        };
        let id = &analysis.session;
        let token = &analysis.token;
        let state = storage::CoordinatorState {
            provider: lead.provider.clone(),
            model: lead.model.clone(),
            thread: thread.clone(),
            protocol_version,
            last_message_id: analysis.source,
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
        let usage = json!({
            "used": self.usage["used"],
            "size": self.usage["size"],
            "sessionModel": session_model,
            "modelOverride": explicit_model.is_some(),
            "effortOverride": explicit_effort.is_some(),
        });
        ensure!(
            storage::save_usage(db, id, token, &lead.provider, thread, &usage)?,
            "分析已被替换"
        );
        Ok(())
    }

    pub fn commit(
        &self,
        db: &Connection,
        analysis: &Analysis,
        lead: &AgentConfig,
        snapshot: &ContextSnapshot,
    ) -> Result<()> {
        self.commit_state(
            db,
            analysis,
            lead,
            PROTOCOL_VERSION,
            serde_json::to_value(snapshot)?,
        )
    }

    pub fn commit_native(
        &self,
        db: &Connection,
        analysis: &Analysis,
        lead: &AgentConfig,
    ) -> Result<()> {
        self.commit_state(
            db,
            analysis,
            lead,
            NATIVE_DIRECT_PROTOCOL_VERSION,
            json!({}),
        )
    }
}

pub(crate) fn cleanup(st: &State, removed: Option<(String, String)>) {
    if let Some((provider, thread)) = removed
        && provider == "antigravity"
    {
        st.agent.clean_agy_conversations(&[thread]);
    }
}
