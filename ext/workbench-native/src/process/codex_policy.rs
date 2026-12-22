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
            Self::SourceQuestion | Self::ComposerPredict => SOURCE_DISABLED,
            Self::Coordinator | Self::NativeDirect | Self::ReadOnly | Self::Worker(_) => &[],
        }
    }

    pub(super) fn restricts_mcp(self) -> bool {
        matches!(self, Self::SourceQuestion | Self::ComposerPredict)
    }

    fn subagent_override(self) -> Option<bool> {
        match self {
            Self::Coordinator | Self::NativeDirect => None,
            Self::Worker(subagents) => Some(subagents == Subagents::Enabled),
            Self::ReadOnly | Self::SourceQuestion | Self::ComposerPredict => Some(false),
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
        if self.restricts_mcp() {
            config["mcp_servers"] = json!({});
            config["web_search"] = json!("disabled");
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
        if !matches!(self, Self::Worker(_) | Self::NativeDirect) {
            thread["approvalPolicy"] = json!("never");
            thread["sandbox"] = json!("read-only");
            turn["approvalPolicy"] = json!("never");
            turn["sandboxPolicy"] = json!({
                "type": "readOnly",
                "networkAccess": self == Self::Coordinator,
            });
        }
        Ok(CodexRequest {
            method,
            thread,
            turn,
        })
    }

    pub(super) fn check_permissions(self, result: &Value) -> Result<()> {
        if !matches!(self, Self::Worker(_) | Self::NativeDirect) {
            // The thread can start offline. The coordinator enables networking per turn.
            ensure!(
                result["approvalPolicy"] == "never"
                    && result["sandbox"]["type"] == "readOnly"
                    && (self == Self::Coordinator || result["sandbox"]["networkAccess"] == false),
                "Codex 未确认只读权限"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOOL_FEATURES: &[&str] = &[
        "plugins",
        "apps",
        "hooks",
        "image_generation",
        "goals",
        "tool_suggest",
        "skill_mcp_dependency_install",
    ];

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
    fn coordinator_inherits_tools_and_requires_read_only_files() -> Result<()> {
        let policy = CodexPolicy::Coordinator;
        let mut command = Command::new("codex");
        policy.configure_process(&mut command);
        assert!(command.get_args().eq(["app-server"]));
        assert!(!policy.restricts_mcp());
        let request = policy.request(
            &RoleConfig::default(),
            &invocation(),
            AgentSession::New,
            None,
            None,
        )?;
        let config = &request.thread["config"];
        assert!(config.get("mcp_servers").is_none());
        assert!(config.get("web_search").is_none());
        for &feature in TOOL_FEATURES {
            assert!(
                config.get(format!("features.{feature}")).is_none(),
                "{feature}"
            );
        }
        assert_eq!(request.thread["sandbox"], "read-only");
        assert_eq!(request.thread["approvalPolicy"], "never");
        assert_eq!(request.turn["approvalPolicy"], "never");
        assert_eq!(
            request.turn["sandboxPolicy"],
            json!({"type":"readOnly","networkAccess":true})
        );
        let mut result = json!({"approvalPolicy":"never","sandbox":request.turn["sandboxPolicy"]});
        policy.check_permissions(&result)?;
        result["sandbox"]["type"] = json!("workspaceWrite");
        assert!(policy.check_permissions(&result).is_err());
        result["sandbox"]["type"] = json!("readOnly");
        result["approvalPolicy"] = json!("on-request");
        assert!(policy.check_permissions(&result).is_err());
        Ok(())
    }

    #[test]
    fn other_read_only_roles_keep_network_and_tool_restrictions() -> Result<()> {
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
            assert_eq!(request.thread["sandbox"], "read-only");
            assert_eq!(request.thread["config"]["agents.enabled"], false);
            assert_eq!(request.thread["config"]["features.multi_agent_v2"], false);
            assert_eq!(
                request.turn["sandboxPolicy"],
                json!({"type":"readOnly","networkAccess":false})
            );
            assert_eq!(request.turn["approvalPolicy"], "never");
            let mut result =
                json!({"approvalPolicy":"never","sandbox":request.turn["sandboxPolicy"]});
            policy.check_permissions(&result)?;
            result["sandbox"]["networkAccess"] = json!(true);
            assert!(policy.check_permissions(&result).is_err());
            result["sandbox"] = json!({"type":"workspaceWrite","networkAccess":false});
            assert!(policy.check_permissions(&result).is_err());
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
            if policy != CodexPolicy::ReadOnly {
                assert!(policy.restricts_mcp());
                request.disable_inherited_mcp(
                    &json!({"config":{"mcp_servers":{"local.api":{}, "docs":{}}}}),
                )?;
                let config = &request.thread["config"];
                assert_eq!(config["web_search"], "disabled");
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
                assert_eq!(
                    request.thread["config"]["mcp_servers"]["workbench_board"], expected_entry,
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
            assert_eq!(request.thread["config"]["mcp_servers"], json!({}));
            request.disable_inherited_mcp(
                &json!({"config":{"mcp_servers":{"workbench_board":{},"docs":{}}}}),
            )?;
            assert_eq!(
                request.thread["config"]["mcp_servers"],
                json!({"workbench_board":{"enabled":false},"docs":{"enabled":false}})
            );
        }
        Ok(())
    }
}
