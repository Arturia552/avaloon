//! Bidirectional `window.avaloon` sandbox bridge protocol, validation, state merging,
//! outgoing prompt/action formatting, and host-to-WebView JSON frame serialization.

use crate::types::{
    CANVAS_BRIDGE_PROMPT_MAX_BYTES, CANVAS_MAX_CONTENT_BYTES, CANVAS_POST_MESSAGE_MAX_BYTES,
    CANVAS_UI_STATE_MAX_BYTES, CanvasKind, CanvasTheme,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{fmt, str::FromStr};

const MAX_RESIZE_HEIGHT: f64 = 100_000.0;
const MAX_REQUEST_ID_CHARS: usize = 128;

/// Host surface currently rendering a canvas preview.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasViewSurface {
    /// Main workspace stage replacing the conversation pane.
    Stage,
    /// Right-side inspector canvas tab.
    #[default]
    Inspector,
    /// Detached standalone preview window.
    Standalone,
}

impl CanvasViewSurface {
    /// Returns the lowercase wire name of this surface.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stage => "stage",
            Self::Inspector => "inspector",
            Self::Standalone => "standalone",
        }
    }
}

impl fmt::Display for CanvasViewSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasViewSurface {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stage" => Ok(Self::Stage),
            "inspector" => Ok(Self::Inspector),
            "standalone" => Ok(Self::Standalone),
            _ => bail!("不支持的画布视图位置: {raw}"),
        }
    }
}

/// Optional delivery mode for `window.avaloon.sendPrompt` / `emitAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasBridgePromptMode {
    /// Queue behind the current active turn.
    Queue,
    /// Interrupt the current active turn when supported.
    Interrupt,
}

impl CanvasBridgePromptMode {
    /// Returns the lowercase wire name (`"queue"` or `"interrupt"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Interrupt => "interrupt",
        }
    }
}

impl fmt::Display for CanvasBridgePromptMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Semantic severity tone accepted by `window.avaloon.toast`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasBridgeToastTone {
    /// Standard neutral toast.
    #[default]
    Default,
    /// Positive completion toast.
    Success,
    /// Caution / warning toast.
    Warning,
    /// Error / destructive toast.
    Danger,
}

impl CanvasBridgeToastTone {
    /// Returns the lowercase wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Danger => "danger",
        }
    }
}

impl fmt::Display for CanvasBridgeToastTone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Settlement status carried in `avaloon_bridge_ack`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasBridgeAckStatus {
    /// Prompt or action dispatched immediately.
    Sent,
    /// Prompt or action queued behind an active turn.
    Queued,
    /// Canvas UI state persisted.
    Saved,
    /// Text copied to host clipboard.
    Copied,
    /// Request rejected by validation, cooldown, gesture, read-only, or host error.
    #[default]
    Rejected,
}

impl CanvasBridgeAckStatus {
    /// Returns the lowercase wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Queued => "queued",
            Self::Saved => "saved",
            Self::Copied => "copied",
            Self::Rejected => "rejected",
        }
    }
}

impl fmt::Display for CanvasBridgeAckStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Host context snapshot pushed into interactive sandboxes via `avaloon_context`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CanvasBridgeContext {
    /// Active canvas identifier.
    pub canvas_id: String,
    /// Active canvas slug.
    pub slug: String,
    /// Active canvas display title.
    pub title: String,
    /// Active canvas content kind.
    pub kind: CanvasKind,
    /// Active canvas version number.
    pub version: i64,
    /// Active appearance theme.
    pub theme: CanvasTheme,
    /// Surface rendering this canvas (`stage`, `inspector`, or `standalone`).
    pub view_mode: CanvasViewSurface,
    /// Whether the backing session is actively running or streaming.
    pub session_busy: bool,
    /// Backing session lifecycle state string.
    pub session_state: String,
    /// Whether mutations and sends are blocked because the session is read-only.
    pub read_only: bool,
    /// Optional concise excerpt of the latest assistant reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_reply_excerpt: Option<String>,
}

/// Host acknowledgement settled into `window.avaloon` Promises via `avaloon_bridge_ack`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CanvasBridgeAck {
    /// Whether the bridged request succeeded.
    pub ok: bool,
    /// Settlement status (`sent`, `queued`, `saved`, `copied`, or `rejected`).
    pub status: CanvasBridgeAckStatus,
    /// Optional human-readable failure or rejection reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional authoritative `uiState` (`Some(Value::Null)` clears; `None` omits field).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
}

impl CanvasBridgeAck {
    /// Constructs a rejected acknowledgement carrying `reason`.
    #[must_use]
    pub fn rejected(reason: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: CanvasBridgeAckStatus::Rejected,
            reason: Some(reason.into()),
            state: None,
        }
    }
}

/// Validated WebView-to-host `window.nsh.postMessage` payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SandboxPostMessage {
    /// Sandbox DOM / runtime initialized.
    Ready,
    /// Sandbox document height updated.
    Resize {
        /// Positive clamped pixel height.
        height: u32,
    },
    /// Uncaught runtime error or `console.error` captured in the sandbox.
    RuntimeError {
        /// Bounded error description.
        message: String,
        /// Optional 1-based line number.
        #[serde(skip_serializing_if = "Option::is_none")]
        line: Option<u32>,
        /// Optional 1-based column number.
        #[serde(skip_serializing_if = "Option::is_none")]
        col: Option<u32>,
    },
    /// External `<a href>` click intercepted by the sandbox.
    LinkClick {
        /// Bounded target href string.
        href: String,
    },
    /// Rendered SVG markup emitted by the Mermaid sandbox.
    MermaidSvg {
        /// Raw Mermaid SVG markup bounded by [`CANVAS_MAX_CONTENT_BYTES`].
        svg: String,
    },
    /// User-initiated prompt dispatched via `window.avaloon.sendPrompt`.
    AvaloonPrompt {
        /// Request identifier echoed in `avaloon_bridge_ack`.
        #[serde(rename = "requestId")]
        request_id: String,
        /// Prompt text bounded by [`CANVAS_BRIDGE_PROMPT_MAX_BYTES`].
        text: String,
        /// Optional delivery mode (`queue` or `interrupt`).
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<CanvasBridgePromptMode>,
        /// Whether a trusted user gesture was active inside the sandbox.
        #[serde(rename = "userActivated")]
        user_activated: bool,
    },
    /// Composer draft prefill requested via `window.avaloon.fillDraft`.
    AvaloonFillDraft {
        /// Draft text bounded by [`CANVAS_BRIDGE_PROMPT_MAX_BYTES`].
        text: String,
    },
    /// User-initiated structured action dispatched via `window.avaloon.emitAction`.
    AvaloonAction {
        /// Request identifier echoed in `avaloon_bridge_ack`.
        #[serde(rename = "requestId")]
        request_id: String,
        /// Trimmed non-empty action identifier.
        action: String,
        /// Optional JSON payload (`Some(Value::Null)` preserves explicit `null`).
        #[serde(skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
        /// Optional delivery mode (`queue` or `interrupt`).
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<CanvasBridgePromptMode>,
        /// Whether a trusted user gesture was active inside the sandbox.
        #[serde(rename = "userActivated")]
        user_activated: bool,
    },
    /// Transient host toast requested via `window.avaloon.toast`.
    AvaloonToast {
        /// Trimmed toast text bounded by [`CANVAS_POST_MESSAGE_MAX_BYTES`].
        message: String,
        /// Optional semantic toast tone.
        #[serde(skip_serializing_if = "Option::is_none")]
        tone: Option<CanvasBridgeToastTone>,
    },
    /// Host clipboard write requested via `window.avaloon.copyText`.
    AvaloonCopy {
        /// Request identifier echoed in `avaloon_bridge_ack`.
        #[serde(rename = "requestId")]
        request_id: String,
        /// Text to copy bounded by [`CANVAS_BRIDGE_PROMPT_MAX_BYTES`].
        text: String,
    },
    /// Canvas UI state persistence requested via `window.avaloon.setState`.
    AvaloonStateSet {
        /// Request identifier echoed in `avaloon_bridge_ack`.
        #[serde(rename = "requestId")]
        request_id: String,
        /// JSON object or `Value::Null` bounded by [`CANVAS_UI_STATE_MAX_BYTES`].
        state: Value,
        /// Whether to replace the entire persisted object instead of shallow merging.
        #[serde(skip_serializing_if = "Option::is_none")]
        replace: Option<bool>,
    },
}

/// Parse rejection metadata carrying an optional `request_id` when a malformed `avaloon_*`
/// request still contains a valid correlation ID for immediate rejection acks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BridgeParseRejection {
    pub(crate) request_id: Option<String>,
    pub(crate) reason: &'static str,
}

/// Validates a standalone canvas UI state JSON value (object or `null`, `<= 64 KiB` UTF-8).
///
/// Returns `Ok(None)` for `Value::Null` and `Ok(Some(object))` for a valid JSON object.
///
/// # Errors
/// Returns an error if `value` is neither a JSON object nor `null`, or if its serialized UTF-8
/// length exceeds [`CANVAS_UI_STATE_MAX_BYTES`].
pub fn validate_canvas_ui_state(value: &Value) -> Result<Option<Value>> {
    match value {
        Value::Null => Ok(None),
        Value::Object(_) => {
            let serialized = serde_json::to_string(value).context("画布状态序列化失败")?;
            ensure!(
                serialized.len() <= CANVAS_UI_STATE_MAX_BYTES,
                "画布状态超过 64 KiB 上限"
            );
            Ok(Some(value.clone()))
        }
        _ => bail!("画布状态必须为 JSON 对象或 null"),
    }
}

/// Merges, replaces, or clears canvas `ui_state` under the single-source 64 KiB JSON contract.
///
/// - When `patch` is `Value::Null`, clears state and returns `Ok(None)`.
/// - When `patch` is a JSON object and `replace` is `true`, replaces `current` with `patch`.
/// - When `patch` is a JSON object and `replace` is `false`, shallow-merges `patch` keys onto
///   `current` (treating `None` or `Some(Value::Null)` as an empty object).
/// - Validates the resulting JSON UTF-8 byte length against [`CANVAS_UI_STATE_MAX_BYTES`].
///
/// # Errors
/// Returns an error if `patch` is neither a JSON object nor `null`, or if the resulting JSON
/// exceeds [`CANVAS_UI_STATE_MAX_BYTES`].
pub fn merge_canvas_ui_state(
    current: Option<&Value>,
    patch: &Value,
    replace: bool,
) -> Result<Option<Value>> {
    match patch {
        Value::Null => Ok(None),
        Value::Object(patch_map) => {
            let merged_map = if replace {
                patch_map.clone()
            } else {
                let mut base = match current {
                    Some(Value::Object(existing)) => existing.clone(),
                    _ => Map::new(),
                };
                for (key, value) in patch_map {
                    base.insert(key.clone(), value.clone());
                }
                base
            };
            let merged = Value::Object(merged_map);
            let serialized = serde_json::to_string(&merged).context("画布状态序列化失败")?;
            ensure!(
                serialized.len() <= CANVAS_UI_STATE_MAX_BYTES,
                "画布状态超过 64 KiB 上限"
            );
            Ok(Some(merged))
        }
        _ => bail!("画布状态必须为 JSON 对象或 null"),
    }
}

fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_owned()
}

fn parse_request_id(obj: &Map<String, Value>) -> Option<String> {
    let raw = obj.get("requestId")?.as_str()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_REQUEST_ID_CHARS {
        return None;
    }
    Some(trimmed.to_owned())
}

fn parse_prompt_mode(obj: &Map<String, Value>) -> std::result::Result<Option<CanvasBridgePromptMode>, &'static str> {
    match obj.get("mode") {
        None => Ok(None),
        Some(Value::String(raw)) => match raw.as_str() {
            "queue" => Ok(Some(CanvasBridgePromptMode::Queue)),
            "interrupt" => Ok(Some(CanvasBridgePromptMode::Interrupt)),
            _ => Err("不支持的发送模式"),
        },
        Some(_) => Err("发送模式必须为 queue 或 interrupt"),
    }
}

fn parse_toast_tone(obj: &Map<String, Value>) -> std::result::Result<Option<CanvasBridgeToastTone>, &'static str> {
    match obj.get("tone") {
        None => Ok(None),
        Some(Value::String(raw)) => match raw.as_str() {
            "default" => Ok(Some(CanvasBridgeToastTone::Default)),
            "success" => Ok(Some(CanvasBridgeToastTone::Success)),
            "warning" => Ok(Some(CanvasBridgeToastTone::Warning)),
            "danger" => Ok(Some(CanvasBridgeToastTone::Danger)),
            _ => Err("不支持的提示样式"),
        },
        Some(_) => Err("提示样式必须为有效字符串"),
    }
}

fn parse_positive_u32(value: Option<&Value>) -> Option<u32> {
    let num = value?.as_f64()?;
    if !num.is_finite() || num <= 0.0 || num > f64::from(u32::MAX) {
        return None;
    }
    let truncated = num.trunc() as u64;
    u32::try_from(truncated).ok().filter(|&n| n > 0)
}

pub(crate) fn parse_sandbox_post_message_detailed(
    raw: &str,
) -> std::result::Result<SandboxPostMessage, BridgeParseRejection> {
    if raw.is_empty() {
        return Err(BridgeParseRejection {
            request_id: None,
            reason: "消息为空",
        });
    }
    let parsed: Value = serde_json::from_str(raw).map_err(|_| BridgeParseRejection {
        request_id: None,
        reason: "消息不是有效 JSON",
    })?;
    let Some(obj) = parsed.as_object() else {
        return Err(BridgeParseRejection {
            request_id: None,
            reason: "消息必须为 JSON 对象",
        });
    };
    let Some(msg_type) = obj.get("type").and_then(Value::as_str) else {
        return Err(BridgeParseRejection {
            request_id: None,
            reason: "缺少消息类型",
        });
    };
    let maybe_req_id = parse_request_id(obj);
    let reject = |reason: &'static str| {
        Err(BridgeParseRejection {
            request_id: maybe_req_id.clone(),
            reason,
        })
    };

    match msg_type {
        "ready" => Ok(SandboxPostMessage::Ready),
        "resize" => {
            let Some(h) = obj.get("height").and_then(Value::as_f64) else {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "resize 高度无效",
                });
            };
            if !h.is_finite() || h <= 0.0 || h > MAX_RESIZE_HEIGHT {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "resize 高度越界",
                });
            }
            Ok(SandboxPostMessage::Resize {
                height: h.round() as u32,
            })
        }
        "runtime_error" => {
            let Some(message) = obj.get("message").and_then(Value::as_str) else {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "运行错误消息为空",
                });
            };
            if message.trim().is_empty() {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "运行错误消息为空",
                });
            }
            Ok(SandboxPostMessage::RuntimeError {
                message: truncate_utf8_bytes(message, CANVAS_POST_MESSAGE_MAX_BYTES),
                line: parse_positive_u32(obj.get("line")),
                col: parse_positive_u32(obj.get("col")),
            })
        }
        "link_click" => {
            let Some(href) = obj.get("href").and_then(Value::as_str) else {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "链接地址为空",
                });
            };
            let trimmed = href.trim();
            if trimmed.is_empty() {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "链接地址为空",
                });
            }
            Ok(SandboxPostMessage::LinkClick {
                href: truncate_utf8_bytes(trimmed, CANVAS_POST_MESSAGE_MAX_BYTES),
            })
        }
        "mermaid_svg" => {
            let Some(svg) = obj.get("svg").and_then(Value::as_str) else {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "Mermaid SVG 内容无效",
                });
            };
            if svg.trim().is_empty() || svg.len() > CANVAS_MAX_CONTENT_BYTES {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "Mermaid SVG 内容为空或超过上限",
                });
            }
            Ok(SandboxPostMessage::MermaidSvg {
                svg: svg.to_owned(),
            })
        }
        "avaloon_prompt" => {
            let Some(request_id) = maybe_req_id.clone() else {
                return reject("缺少有效的 requestId");
            };
            let Some(text) = obj.get("text").and_then(Value::as_str) else {
                return reject("提示词不能为空");
            };
            if text.trim().is_empty() {
                return reject("提示词不能为空");
            }
            if text.len() > CANVAS_BRIDGE_PROMPT_MAX_BYTES {
                return reject("提示词超过 16 KiB 上限");
            }
            let mode = match parse_prompt_mode(obj) {
                Ok(mode) => mode,
                Err(reason) => return reject(reason),
            };
            let Some(user_activated) = obj.get("userActivated").and_then(Value::as_bool) else {
                return reject("缺少用户手势状态标记");
            };
            Ok(SandboxPostMessage::AvaloonPrompt {
                request_id,
                text: text.to_owned(),
                mode,
                user_activated,
            })
        }
        "avaloon_fill_draft" => {
            let Some(text) = obj.get("text").and_then(Value::as_str) else {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "草稿内容不能为空",
                });
            };
            if text.trim().is_empty() || text.len() > CANVAS_BRIDGE_PROMPT_MAX_BYTES {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "草稿内容为空或超过 16 KiB 上限",
                });
            }
            Ok(SandboxPostMessage::AvaloonFillDraft {
                text: text.to_owned(),
            })
        }
        "avaloon_action" => {
            let Some(request_id) = maybe_req_id.clone() else {
                return reject("缺少有效的 requestId");
            };
            let Some(raw_action) = obj.get("action").and_then(Value::as_str) else {
                return reject("动作名称不能为空");
            };
            let action = raw_action.trim();
            if action.is_empty() {
                return reject("动作名称不能为空");
            }
            let mode = match parse_prompt_mode(obj) {
                Ok(mode) => mode,
                Err(reason) => return reject(reason),
            };
            let Some(user_activated) = obj.get("userActivated").and_then(Value::as_bool) else {
                return reject("缺少用户手势状态标记");
            };
            let payload = obj.get("payload").cloned();
            let mut total_bytes = action.len();
            if let Some(ref payload_val) = payload {
                let Ok(serialized) = serde_json::to_string(payload_val) else {
                    return reject("动作载荷不可序列化");
                };
                total_bytes = total_bytes.saturating_add(serialized.len());
            }
            if total_bytes > CANVAS_BRIDGE_PROMPT_MAX_BYTES {
                return reject("动作载荷超过 16 KiB 上限");
            }
            Ok(SandboxPostMessage::AvaloonAction {
                request_id,
                action: action.to_owned(),
                payload,
                mode,
                user_activated,
            })
        }
        "avaloon_toast" => {
            let Some(raw_msg) = obj.get("message").and_then(Value::as_str) else {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "提示内容不能为空",
                });
            };
            let message = raw_msg.trim();
            if message.is_empty() || message.len() > CANVAS_POST_MESSAGE_MAX_BYTES {
                return Err(BridgeParseRejection {
                    request_id: None,
                    reason: "提示内容为空或超过上限",
                });
            }
            let tone = match parse_toast_tone(obj) {
                Ok(tone) => tone,
                Err(reason) => {
                    return Err(BridgeParseRejection {
                        request_id: None,
                        reason,
                    });
                }
            };
            Ok(SandboxPostMessage::AvaloonToast {
                message: message.to_owned(),
                tone,
            })
        }
        "avaloon_copy" => {
            let Some(request_id) = maybe_req_id.clone() else {
                return reject("缺少有效的 requestId");
            };
            let Some(text) = obj.get("text").and_then(Value::as_str) else {
                return reject("复制内容不能为空");
            };
            if text.is_empty() {
                return reject("复制内容不能为空");
            }
            if text.len() > CANVAS_BRIDGE_PROMPT_MAX_BYTES {
                return reject("复制内容超过 16 KiB 上限");
            }
            Ok(SandboxPostMessage::AvaloonCopy {
                request_id,
                text: text.to_owned(),
            })
        }
        "avaloon_state_set" => {
            let Some(request_id) = maybe_req_id.clone() else {
                return reject("缺少有效的 requestId");
            };
            let replace = match obj.get("replace") {
                None => None,
                Some(Value::Bool(flag)) => Some(*flag),
                Some(_) => return reject("replace 参数必须为布尔值"),
            };
            let Some(state) = obj.get("state") else {
                return reject("画布状态必须为 JSON 对象或 null");
            };
            match validate_canvas_ui_state(state) {
                Ok(_) => Ok(SandboxPostMessage::AvaloonStateSet {
                    request_id,
                    state: state.clone(),
                    replace,
                }),
                Err(err) => {
                    let msg = err.to_string();
                    if msg.contains("64 KiB") {
                        reject("画布状态超过 64 KiB 上限")
                    } else {
                        reject("画布状态必须为 JSON 对象或 null")
                    }
                }
            }
        }
        _ => Err(BridgeParseRejection {
            request_id: None,
            reason: "未知的沙箱消息类型",
        }),
    }
}

/// Parses and validates a raw JSON string posted from a canvas sandbox WebView.
#[must_use]
pub fn parse_sandbox_post_message(raw: &str) -> Option<SandboxPostMessage> {
    parse_sandbox_post_message_detailed(raw).ok()
}

/// Formats an outgoing user prompt dispatched from a canvas sandbox (`[画布 slug vN]`).
#[must_use]
pub fn format_bridge_prompt_text(slug: &str, version: i64, text: &str) -> String {
    let clean_slug = slug.trim();
    let label = if clean_slug.is_empty() {
        "canvas"
    } else {
        clean_slug
    };
    let ver = version.max(1);
    let body = text.trim();
    if body.is_empty() {
        format!("[画布 {label} v{ver}]")
    } else {
        format!("[画布 {label} v{ver}]\n{body}")
    }
}

/// Formats an outgoing structured action dispatched from a canvas sandbox
/// (`[画布交互 slug vN · action]`).
#[must_use]
pub fn format_bridge_action_text(
    slug: &str,
    version: i64,
    action: &str,
    payload: Option<&Value>,
) -> String {
    let clean_slug = slug.trim();
    let label = if clean_slug.is_empty() {
        "canvas"
    } else {
        clean_slug
    };
    let ver = version.max(1);
    let act = action.trim();
    let header = format!("[画布交互 {label} v{ver} · {act}]");
    match payload {
        None | Some(Value::Null) => header,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                header
            } else {
                format!("{header}\n{trimmed}")
            }
        }
        Some(other) => {
            let json = serde_json::to_string_pretty(other)
                .or_else(|_| serde_json::to_string(other))
                .unwrap_or_default();
            if json.is_empty() {
                header
            } else {
                format!("{header}\n```json\n{json}\n```")
            }
        }
    }
}

/// Serializes an `avaloon_theme` host-to-WebView JSON frame.
#[must_use]
pub fn format_bridge_theme_message(theme: CanvasTheme) -> String {
    serde_json::to_string(&json!({
        "type": "avaloon_theme",
        "theme": theme.as_str(),
    }))
    .unwrap_or_else(|_| r#"{"type":"avaloon_theme","theme":"light"}"#.to_owned())
}

/// Serializes an `avaloon_context` host-to-WebView JSON frame.
#[must_use]
pub fn format_bridge_context_message(context: &CanvasBridgeContext) -> String {
    serde_json::to_string(&json!({
        "type": "avaloon_context",
        "context": context,
    }))
    .unwrap_or_else(|_| r#"{"type":"avaloon_context","context":{}}"#.to_owned())
}

/// Serializes an `avaloon_state_sync` host-to-WebView JSON frame.
#[must_use]
pub fn format_bridge_state_sync_message(state: Option<&Value>) -> String {
    let state_val = match state {
        Some(val) if val.is_object() => val.clone(),
        _ => Value::Null,
    };
    serde_json::to_string(&json!({
        "type": "avaloon_state_sync",
        "state": state_val,
    }))
    .unwrap_or_else(|_| r#"{"type":"avaloon_state_sync","state":null}"#.to_owned())
}

/// Serializes an `avaloon_bridge_ack` host-to-WebView JSON frame.
#[must_use]
pub fn format_bridge_ack_message(request_id: &str, ack: &CanvasBridgeAck) -> String {
    let mut map = Map::new();
    map.insert(
        "type".to_owned(),
        Value::String("avaloon_bridge_ack".to_owned()),
    );
    map.insert(
        "requestId".to_owned(),
        Value::String(request_id.to_owned()),
    );
    map.insert("ok".to_owned(), Value::Bool(ack.ok));
    map.insert(
        "status".to_owned(),
        Value::String(ack.status.as_str().to_owned()),
    );
    if let Some(reason) = ack.reason.as_deref().filter(|s| !s.is_empty()) {
        map.insert("reason".to_owned(), Value::String(reason.to_owned()));
    }
    if let Some(state) = &ack.state
        && (state.is_object() || state.is_null())
    {
        map.insert("state".to_owned(), state.clone());
    }
    serde_json::to_string(&Value::Object(map)).unwrap_or_else(|_| {
        r#"{"type":"avaloon_bridge_ack","requestId":"","ok":false,"status":"rejected"}"#.to_owned()
    })
}

/// Parses a loose JS ack JSON value into [`CanvasBridgeAck`], preserving explicit `state: null`.
#[must_use]
pub fn bridge_ack_from_value(value: &Value) -> CanvasBridgeAck {
    let Some(obj) = value.as_object() else {
        return CanvasBridgeAck::rejected("无效的宿主回执");
    };
    let ok = obj.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let status = match obj.get("status").and_then(Value::as_str) {
        Some("sent") => CanvasBridgeAckStatus::Sent,
        Some("queued") => CanvasBridgeAckStatus::Queued,
        Some("saved") => CanvasBridgeAckStatus::Saved,
        Some("copied") => CanvasBridgeAckStatus::Copied,
        Some("rejected") => CanvasBridgeAckStatus::Rejected,
        _ if ok => CanvasBridgeAckStatus::Sent,
        _ => CanvasBridgeAckStatus::Rejected,
    };
    let reason = obj
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let state = obj
        .get("state")
        .filter(|v| v.is_object() || v.is_null())
        .cloned();
    CanvasBridgeAck {
        ok,
        status,
        reason,
        state,
    }
}
