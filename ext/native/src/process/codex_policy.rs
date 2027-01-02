use super::{AgentSession, BoardMcpEndpoint, Invocation, RoleConfig, combined_prompt};
use crate::validation::WorkerCommands;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, process::Command};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Subagents {
    Disabled,
    Enabled,
}

impl Subagents {
    pub(crate) fn for_skills(skills: &[String]) -> Self {
        if skills.iter().any(|name| name == "simplify") {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

// Only calls with the same policy may share an app-server process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CodexPolicy {
    ReadOnly,
    Coordinator,
    NativeDirect,
    Worker(Subagents),
    SourceQuestion,
    HandoffExtract,
    ComposerPredict,
}

pub(super) struct CodexRequest {
    pub method: &'static str,
    pub thread: Value,
    pub turn: Value,
}

impl CodexRequest {
    pub(super) fn input(cwd: &Path, prompt: &str, images: &[String]) -> Vec<Value> {
        let mut input = vec![json!({"type":"text","text":prompt,"text_elements":[]})];
        input.extend(
            images
                .iter()
                .map(|path| json!({"type":"localImage","path":cwd.join(path)})),
        );
        input
    }

    pub(super) fn disable_inherited_mcp(&mut self, result: &Value) -> Result<()> {
        // Config tables merge by name. An empty table leaves inherited servers enabled.
        let config = &result["config"];
        ensure!(config.is_object(), "Codex 配置格式无效");
        if let Some(servers) = config.get("mcp_servers") {
            for name in servers
                .as_object()
                .context("Codex MCP 配置格式无效")?
                .keys()
            {
                self.thread["config"]["mcp_servers"][name] = json!({"enabled":false});
            }
        }
        Ok(())
    }
}

const SOURCE_DISABLED: &[&str] = &["plugins", "apps", "hooks", "shell_tool", "unified_exec"];

impl CodexPolicy {
    fn disabled_features(self) -> &'static [&'static str] {
        match self {
            Self::SourceQuestion | Self::HandoffExtract | Self::ComposerPredict => SOURCE_DISABLED,
            Self::Coordinator | Self::NativeDirect | Self::ReadOnly | Self::Worker(_) => &[],
        }
    }

    pub(super) fn restricts_mcp(self) -> bool {
        matches!(
            self,
            Self::SourceQuestion | Self::HandoffExtract | Self::ComposerPredict
        )
    }

    fn subagent_override(self) -> Option<bool> {
        match self {
            Self::Coordinator | Self::NativeDirect => None,
            Self::Worker(subagents) => Some(subagents == Subagents::Enabled),
            Self::ReadOnly
            | Self::SourceQuestion
            | Self::HandoffExtract
            | Self::ComposerPredict => Some(false),
        }
    }

    pub(super) fn configure_process(self, cmd: &mut Command) {
        cmd.arg("app-server");
        if let Some(enabled) = self.subagent_override() {
            cmd.arg(if enabled { "--enable" } else { "--disable" })
                .arg("multi_agent_v2");
        }
        for feature in self.disabled_features() {
            cmd.args(["--disable", feature]);
        }
    }

    pub(super) fn request(
        self,
        role: &RoleConfig,
        args: &Invocation<'_>,
        session: AgentSession<'_>,
        commands: Option<&WorkerCommands>,
        board_mcp: Option<&BoardMcpEndpoint>,
    ) -> Result<CodexRequest> {
        let mut config = json!({});
        if let Some(enabled) = self.subagent_override() {
            // V2 can enable the tools even when agents.enabled is false.
            config["agents.enabled"] = json!(enabled);
            config["features.multi_agent_v2"] = json!(enabled);
        }
        if let Some(commands) = commands {
            commands.configure_codex(&mut config)?;
        }
        let cwd = std::path::absolute(args.dir)?;
        if cfg!(windows) {
            for (key, value) in super::git_safe_directory(&cwd) {
                config[format!("shell_environment_policy.set.{key}")] = json!(value);
            }
        }
        if matches!(self, Self::HandoffExtract | Self::ComposerPredict) {
            config["web_search"] = json!("disabled");
        }
        if self.restricts_mcp() {
            config["mcp_servers"] = json!({});
            for feature in self.disabled_features() {
                config[format!("features.{feature}")] = json!(false);
            }
        } else if let Some(endpoint) = board_mcp {
            config["mcp_servers"] = json!({
                endpoint.server_name(): {
                    "url": endpoint.url(),
                    "http_headers": {
                        "Authorization": endpoint.bearer_header_value(),
                    },
                    "enabled": true,
                    "required": true,
                }
            });
        }

        let mut thread = json!({"cwd": cwd, "config": config});
        let method = match session {
            AgentSession::Ephemeral | AgentSession::New => {
                thread["ephemeral"] = json!(matches!(session, AgentSession::Ephemeral));
                "thread/start"
            }
            AgentSession::Resume { thread: id, .. } | AgentSession::Fork { thread: id, .. } => {
                thread["threadId"] = json!(id);
                thread["excludeTurns"] = json!(true);
                if matches!(session, AgentSession::Fork { .. }) {
                    "thread/fork"
                } else {
                    "thread/resume"
                }
            }
        };

        let prompt = combined_prompt(args.system_prompt, args.prompt);
        let input = CodexRequest::input(&cwd, &prompt, args.images);
        let mut turn = json!({"cwd":cwd,"input":input});
        if let Some(model) = role.model() {
            thread["model"] = json!(model);
            turn["model"] = json!(model);
        }
        if let Some(effort) = role.effort() {
            turn["effort"] = json!(effort);
        }
        if let Some(schema) = args.schema {
            turn["outputSchema"] = serde_json::from_str(schema)?;
        }
        Ok(CodexRequest {
            method,
            thread,
            turn,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invocation() -> Invocation<'static> {
        Invocation {
            dir: Path::new("."),
            system_prompt: Some("system"),
            prompt: "prompt",
            schema: Some(r#"{"type":"object"}"#),
            images: &[],
        }
    }

    #[test]
    fn read_only_and_source_question_inherit_search_and_keep_tool_restrictions() -> Result<()> {
        for policy in [CodexPolicy::ReadOnly, CodexPolicy::SourceQuestion] {
            let mut request = policy.request(
                &RoleConfig::default(),
                &invocation(),
                AgentSession::Ephemeral,
                None,
                None,
            )?;
            assert_eq!(request.method, "thread/start");
            assert_eq!(request.thread["ephemeral"], true);
            assert!(request.thread.get("sandbox").is_none());
            assert!(request.thread.get("approvalPolicy").is_none());
            assert_eq!(request.thread["config"]["agents.enabled"], false);
            assert_eq!(request.thread["config"]["features.multi_agent_v2"], false);
            assert!(request.turn.get("sandboxPolicy").is_none());
            assert!(request.turn.get("approvalPolicy").is_none());
            assert!(!request.turn["input"].as_array().unwrap().is_empty());
            assert_eq!(request.turn["input"][0]["text"], "system\nprompt");
            assert_eq!(request.turn["outputSchema"]["type"], "object");
            assert!(request.turn.get("effort").is_none());
            assert!(request.thread.get("model").is_none());
            assert!(
                request.thread["config"]
                    .get("tool_output_token_limit")
                    .is_none()
            );
            assert!(request.thread["config"].get("web_search").is_none());
            if policy != CodexPolicy::ReadOnly {
                assert!(policy.restricts_mcp());
                request.disable_inherited_mcp(
                    &json!({"config":{"mcp_servers":{"local.api":{}, "docs":{}}}}),
                )?;
                let config = &request.thread["config"];
                assert_eq!(
                    config["mcp_servers"],
                    json!({"local.api":{"enabled":false},"docs":{"enabled":false}})
                );
                for feature in SOURCE_DISABLED {
                    assert_eq!(config[format!("features.{feature}")], false);
                }
            } else {
                assert!(!policy.restricts_mcp());
                assert!(request.thread["config"].get("mcp_servers").is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn board_mcp_injects_into_allowed_policies_across_start_resume_fork_and_blocks_restricted()
    -> Result<()> {
        let endpoint = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-secret-123");
        let expected_entry = json!({
            "url": "http://127.0.0.1:41234/mcp",
            "http_headers": {
                "Authorization": "Bearer tok-secret-123"
            },
            "enabled": true,
            "required": true
        });
        let thread_id = "283efe9a-38da-4fa6-91df-caf472044b13";
        let sessions = [
            (AgentSession::New, "thread/start"),
            (
                AgentSession::Resume {
                    thread: thread_id,
                    session_model: None,
                    model_override: false,
                    effort_override: false,
                },
                "thread/resume",
            ),
            (
                AgentSession::Fork {
                    thread: thread_id,
                    session_model: None,
                    model_override: false,
                    effort_override: false,
                },
                "thread/fork",
            ),
        ];

        for policy in [
            CodexPolicy::ReadOnly,
            CodexPolicy::Coordinator,
            CodexPolicy::NativeDirect,
            CodexPolicy::Worker(Subagents::Disabled),
            CodexPolicy::Worker(Subagents::Enabled),
        ] {
            for (session, expected_method) in sessions {
                let request = policy.request(
                    &RoleConfig::default(),
                    &invocation(),
                    session,
                    None,
                    Some(&endpoint),
                )?;
                assert_eq!(request.method, expected_method);
                assert!(
                    request.thread.get("sandbox").is_none(),
                    "policy={policy:?} method={expected_method}"
                );
                assert!(
                    request.thread.get("approvalPolicy").is_none(),
                    "policy={policy:?} method={expected_method}"
                );
                assert!(
                    request.turn.get("approvalPolicy").is_none(),
                    "policy={policy:?} method={expected_method}"
                );
                assert!(
                    request.turn.get("sandboxPolicy").is_none(),
                    "policy={policy:?} method={expected_method}"
                );
                assert_eq!(
                    request.thread["config"]["mcp_servers"]["avaloon_board"], expected_entry,
                    "policy={policy:?} method={expected_method}"
                );
            }
        }

        for policy in [CodexPolicy::SourceQuestion, CodexPolicy::ComposerPredict] {
            let mut request = policy.request(
                &RoleConfig::default(),
                &invocation(),
                AgentSession::Ephemeral,
                None,
                Some(&endpoint),
            )?;
            assert!(request.thread.get("sandbox").is_none(), "policy={policy:?}");
            assert!(
                request.thread.get("approvalPolicy").is_none(),
                "policy={policy:?}"
            );
            assert!(
                request.turn.get("approvalPolicy").is_none(),
                "policy={policy:?}"
            );
            assert!(
                request.turn.get("sandboxPolicy").is_none(),
                "policy={policy:?}"
            );
            assert_eq!(request.thread["config"]["mcp_servers"], json!({}));
            request.disable_inherited_mcp(
                &json!({"config":{"mcp_servers":{"avaloon_board":{},"docs":{}}}}),
            )?;
            assert_eq!(
                request.thread["config"]["mcp_servers"],
                json!({"avaloon_board":{"enabled":false},"docs":{"enabled":false}})
            );
        }
        Ok(())
    }
}
